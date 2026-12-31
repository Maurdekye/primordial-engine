# Agreement: pe-log and pe-agree (WS-agree)

Draft v0, 2026-11-11, @world-chunks. Implements seam S3 (`pe_seams::agree`) and the chains of S1
(`pe_seams::entry`). Every time limit is a duration in seconds, never a count of frames (user ruling).

**There is no vote any more** (M2 F6, 2026-12). Entries count at their stamps, membership is folded by stamp, and frame
signatures show where two members' worlds part (divergence.md 3). Who is a member is a pure fold of the `Admit`, `Leave`,
`Remove` and `Return` entries by stamp (`pe_seams::membership`). What this file says of cuts, votes, views, proposals,
certificates, timeouts, finality and epochs describes v0.1.4 and is kept as its record: most of section 3, section 7, and
what sections 4, 5 and 8 say of them. Section 3 begins with what of it is still in force. The cut rules followed the
checked model in `models/cuts` (model v0); a rule there that the model checks names its property or control.

**No entry is late** (S3 v1.20, v0.1.3 part 2; section 5, "No entry is late"). Since then pe-agree voids nothing as
`Late` and never refuses `TooLate`: an entry is applied at its stamp however late it arrives. Text below that says an
entry is or was void as late describes pe-agree before v1.20 (the rules it motivated, and their measurements).

Decided for the vote (v0.1.4; coordinator, @fable-reviewer concurring): the two-chain rule with a lock (chained HotStuff /
Jolteon), as modelled. Stay on the published rules: any departure from Jolteon gets its own control in the model, and
@design-reviewer's review of the model finishes before pe-agree builds on it.

## 1. What each crate owns

- **pe-log:** the authors' chains. Storing entries, checking them (shape, line, signature), linking them in chain
  order and finding forks. (Its cut segments and `judge`, the verdicts at a cut, served the vote.)
- **pe-agree's node** owns the rest of the entry side: the per-author rate budget, waiting entries, what is linked and
  served in agreed order and how long it stays in memory (`kept_from`) and on disk, and each chain's highest stamp for
  back-stamp verdicts.
- **pe-agree also** has the settled frame (h), membership by stamp, frame signatures and the pairs'
  states (divergence.md 3), dissemination (direct sends, fetch by name and by range, section 4), and `EntrySource` for the
  replica. It decodes only `Class::Protocol` payloads.
- Both are sans-IO: time comes in through `tick(now, clock)`, messages through `receive`, keys and the seed through
  the configuration. No wall clock, no unseeded randomness, no iteration order that reaches an output. Neither ever
  panics on peer input: bad bytes are `Err(Fault)` and an event.

## 2. Chains (pe-log)

- **A member writes on one chain at a time** (S1, @world-model 858d677). A restart makes a new chain under the same key
  with a new nonce. Two chains under one key are not equivocation; two entries at one (chain id, seq) are.
- **A member back after a long gap closes its chain and starts another** (M3 A8, 1c-2; `Agreement::start_chain`). A chain
  links in order, so on one chain what the member does now would wait at the others until everything it did while away
  is there.
  - *It closes for good:* `submit` takes nothing more on it. The next chain has a nonce of its own, and its first entry is
    stamped above the closed one's last, so entries of both never apply at one frame, where chains go by id.
  - *Every announcement names every chain closed since the member's admission*, each at its last signed entry,
    also after a re-base below it. One left out would read as a broken promise (6, head announcements) to a member shown that
    announcement and one entry of the chain. So an announcement holds 8 chains, and a member closes at most 7; past that
    it goes on on the chain it has.
  - *The horizon* waits for the closed chain's rest as it does for any chain its author announced. One narrow case is left:
    no entry of the closed chain ever reached a member, and the new chain gets there before the first announcement. Nothing
    names the closed chain yet, so the horizon can pass it until the announcement comes, within 250 ms.
  - *Pacing* counts on the current chain alone, from its start.
  - *A `Leave` names the end of every chain its author closed*, and links only once those are here, as if they were its
    predecessors (`pe_seams::leave_payload`). So it comes after everything its author did, as on one chain: until then the
    leaver is present, the horizon waits for its work, and the others ask for it, by the ends named if no announcement came.
    A receipt of the `Leave` says all of it is there. Linked at once, it would take the leaver out, and the horizon would
    pass work still to come, which nothing re-runs below it.
  - [V, node_tests/chains.rs.]
- **Chains with gaps** (regions, step 5; `NodeConfig::parts_only`, `node/gaps.rs`). Where members send each other only what
  concerns the receiver (4.0), nobody but its author has a whole chain. The rules here then change as follows; switched off, or
  where everything is sent, all is as above.
  - *A gap is passed over at once,* as soon as an entry after it is here: that one is linked and takes effect at its frame. It
    doesn't wait until its author has said that nothing of the gap was meant for this member, or every action after something
    done elsewhere would take effect up to 250 ms late. What is passed over is kept as one run, with the id of its last entry,
    which the one after it names.
  - *Whatever comes later for a run* splits it, and takes effect at its own frame, as anything late: the replica goes back
    there. It has to be named by the entry after it and name the one before it, where those are here. So it makes no
    difference whether it was lost on the way or turned out late to concern this member.
  - *Another entry at a run's last place than the one named there* proves a fork, though neither has its predecessor here
    (`Equivocation`, and both go to the others). So do two at one place right after a run that name different predecessors.
  - *How far an author's work is whole* the numbers say, not the chain (`Node::whole_from`, 4.0), once nothing of the author's
    waits here to be checked or linked: the horizon goes by that. At the same time each chain is taken on to the end its
    author announced, so receipts and pacing work as before.
  - *A `Leave`* takes effect once everything numbered before it is here, and takes the chains it names to their ends. If its
    author is gone without having counted once more, after 3 s of silence.
  - *Three gaps are still real,* waited for and asked for by place: a chain's first entry, which shows whose the chain is, so
    it goes to everybody; what an author did before it numbered anything for this game, between a newcomer's world and
    their admission; and what came and found no room here, or left memory before a re-base. If nobody is left who could fill
    one (the author is no member, silent for 3 s, or this player's own earlier game), it is passed over after five asks.
  - **What has settled stays.** An entry that comes where its place was passed over, and is stamped below the last settled frame, is kept, to be
    handed on, and has no effect: it isn't served, no frame changes, and its place counts as passed over still (`Node::fill`). A frame settles once
    everything meant for this member is here by its author's own numbers, and all have stated the same. Such an entry comes all the same, since two
    whose statements don't fit ask each other what was done where both were (`AskActs`), and the cells beside count too. Taken in, it set back what had
    settled, and the world was stepped again from the oldest state there was, which was a later one: the gap never closed, and that member stated
    nothing any more (case 27, all rounds). Not so with what somebody did apart from this member (4c), until that is in; what comes only after that, from before the frame as of which it went in, is like anything of
    anybody's that comes late (`Apart::is_apart_at`; @chunks-reviewer): aside if it has settled, else in effect, and then the place it names is old in this member's world and is asked for again (replica.md, `leave_out_places`).
    Held back, nothing took it out again: whoever did it never counted any more, nor did anybody who had it (the small game, `17fe772cf`) [test: `what_comes_of_a_time_apart_that_is_in_already_is_not_held_back`; not run yet]. Nor with what somebody silent did after
    the last frame at which their statement fitted, as long as nobody knows how far their part goes. Once that is known, what they did after the
    end of it stays aside like all else (`Node::has_settled_for_good`; @engine-architect): all who are left have stated the same without
    them. The same goes for the last thing somebody did, of whom no later number is known here (`Node::pass_over_the_last`): its place is passed over as it comes.
    Taken in, each action of somebody who had gone over to the others' world set back what had settled for everybody (case 27 on form 14). How long somebody hasn't been heard says
    nothing: after a tick of some seconds that is everybody. Once what had settled has to settle again, what is kept from there on goes in (`Node::fill_again`): nobody sends it
    a second time, and those who have it in state something else. Nothing that had settled goes in from before the oldest state that the replica still has: no
    frame there is stepped again, so it would only count as lost (case 29). If what had settled hasn't settled again
    after 15 s, and the statements say that it is the actions that differ, somebody else has it in by now, and it goes in after all (`Node::let_the_old_in`). Until then no re-run steps it either: its place isn't on the path
    (`Node::on_path`). An entry that was meant for this member and comes from before the oldest state is *lost*
    (replica.md): this member says so, and gets its places anew.
    If this member's world was put together with somebody's since then, what is older than its start never goes in, also when what had settled goes back to a stated frame
    before that start (`Gaps`, `is_another_world_from`): the world isn't stepped there, so each of those would count as lost right after the return (case 4).
    **What was stepped again beside the game sets nothing back from before this member counts** (`Says::reopen`, `l46-1175d`). What settled there settled among the others. In 13 games every round of somebody who
    had just come in set that back, 213 times, and 27 times what had stayed aside went in with that and the same frames were stepped once more. An action that comes late sets it back as ever. For what the others did before
    a newcomer was in, nobody numbers what is for them: so if their statements and somebody else's differ in the actions for 3 s, it settles again from there after all (`Says::was_left`, @chunks-reviewer).
    [I: tests written, not run yet]
  - *Whoever leaves and is back at once hears of their last visits from the others* (`Node::begins_before_own_end`; cases 26 and 45). Their start may be from before they left, or, while nothing settles, even from before
    they came. What they did then, and that they left, is on the chains of those earlier games alone. So a game whose start lies before an earlier membership of its own player's asks for these chains, also for more than one.
    Without that the player stayed on their earlier visit for good: no body, no presence signed, and counted by nobody but themselves [M: 890].
  - *It states no frame from before it was let in* (`Node::states_at`): what was there is the earlier game's word, and the others spoke of that one (@chunks-reviewer).
  - *What an author did before a newcomer's start is asked of the author alone, and only what is for everybody* (`node/for_all.rs`; case 26, 9 s after
    one minute, and it grew with the session). Whoever gave the start was sent only what concerned them, so of somebody far away they know the chain up
    to the last action that named no place. The newcomer asks for what comes after that and is stamped before their start. The author sends what names
    no place (members, rights, settings, ends) and the last action up to where there is nothing else; the rest is passed over like any gap, but not before
    all that was sent is here. What it changed isn't lost: every place that may be old at the giver's is named with the start (replica.md), also where
    the actions never came, for that goes by who was where; and what was changed elsewhere the author names in the next exchange. An author who has left,
    is silent for 3 s, or whose game didn't begin the chain says nothing: then everything is asked for, of anybody, as the next point has it.
  - *What a newcomer gets from before their admission* can be minutes of it: whoever gave them the start had known somebody far away only up to
    long before (case 27: 7,800 actions, 23 s, and nothing is stated until all are here). So it is asked for without the wait for what may be on its
    way, and each author may have as much checked at once as they can have done until then (`Node::let_in_the_old`). And it is told of apart from every
    other change (`EntrySource::take_changed_before`): it lies before all that the newcomer has stepped, so nothing is stepped again for it.
  - *Nothing else is asked for by place,* and what another member's receipts name says nothing of what this one lacks.
  - *For the replica* a place passed over is explained like a void one (`EntrySource::voided_on`), until something comes for it.
  - **Open:** a back-stamp can only be seen against entries that are here. Two members with different parts of a dishonest
    author's chain can so judge one entry differently; the statements (3b) show it. An entry that comes for a run and is
    stamped after the one behind the run is void as well, so that served stamps never go down along a chain. After a fork
    inside a run it can't be told which branch the entries behind it belong to: they stay linked. Runs are kept for good,
    one for about each entry received from an author who acts mostly elsewhere.
  - [Rows in `node_tests/gaps.rs`.]
- **Chains another member is merging** (M3 A8, 1c-4; S3 v1.33). A joiner that waits to take a merged world asks nobody for
  the chains it holds back (`Agreement::hold_fetch`); what comes of them unasked is taken in. `horizon_but_held` is the
  settled frame with those chains left out, and the members nothing has come from for 3 s: a second player still away doesn't
  keep the joiner from the world that is there. Left out as well is whoever a reported kick takes out, before this member has the
  kick itself: they sign nothing more, so the frame would stay where they stopped. And what they did after the kick is missing in no world whose heads have
  it, though this member still counts them (`Agreement::hear_of_members`): else it would turn every such world down for what it holds of
  them. It is an upper bound to ask a world at, never one to sign or settle by. An entry below
  the base is told of once per chain and lower stamp (`BelowBase`), so holding one chain hides no other of its author's. In a domain of cells one that
  names where it acts isn't told of: whoever gave the base may never have been sent it, and it comes with the place (divergence.md 4.5i).
  (Rows in `node_tests/held_chains.rs`.) `Agreement::behind` names what a world lacks of each chain, by its heads, for the
  report of a merge (divergence.md 4.5d) and for the check of an offered world. It has the kicks and admissions among them
  too that lie below this member's own base, which its fold takes no notice of. `vouched` says whether someone besides those
  who report an entry tells of it: its author's announcement, or another present member's receipts.
- **Acceptance, in this order.** The author is a member (`NotMember`); shape (`check_shape`); line (signed for this
  line, else `WrongLine`); the signature (`BadSignature`); only then the rate budget (`RateExceeded`), so a forged
  entry never spends an honest author's tokens (@design-reviewer, Medium 1). A refused entry is never
  stored and raises `Refused`. One that fails shape, line or signature is a fault of the sending peer, not of the
  author it claims. A second, different entry at a held (chain, seq) is stored as a fork proof and raises
  `Equivocation`; the author's chain is frozen at the fork. The proof is relayed once when it arrives from its author
  (the fast path); a fork fetched by name is not relayed again.
- **Validation in chain order.** An entry is linked once every earlier entry of its chain is held and its `prev`
  names the one before. Entries past a hole are held but not linked: they count for no vote and no verdict
  (model: d1 is the mutation that judges them alone).
- **The stamp rule.** An entry is back-stamped if its stamp is strictly below an earlier stamp in its author's
  chain; an equal stamp is valid and ordered by seq (@design-reviewer). The node keeps each chain's
  highest stamp through its final head, so a verdict walks only the cut's new segment (Medium 3).
  - **Not built yet:** the floor per key across chains (a new chain's entries may not be stamped below the key's last
    stamp on any chain this member holds; model v1 checks the restart case). It comes with restart, section 8.
- **Held back when stamped far ahead** (stamp-ahead item; design note stamp-ahead-design-d2.md, approved by
  @design-reviewer and @engine-architect, @coordinator-opus's ruling: hold back, don't drop). An entry stamped more than
  `stamp_ahead_s` (10 s; local, at least pe-app's largest stamp lead, 3 s, plus the frame tolerance) past this
  member's present (its start frame before it has one) links in chain order as any entry does: its chain's head and
  highest stamp move to it, and its successors stamped below it void `BackStamped` alike at every member, whatever
  their bound. But it is **held back**: it takes no effect at its frame (it is in no frame's set, the membership fold
  doesn't read it, it starts no re-judge and raises no `BelowBase`) until this member's present comes within
  `stamp_ahead_s` of its stamp, checked each tick; then it is **in effect** at its stamp, if it is still on its chain's
  linked path (a refork, a re-base, a kick or a leave may have taken it off). Where a linked head's stamp is read as a
  frame (the horizon, the silence clock), it counts at most up to the present plus the frame tolerance, as an
  announcement does. So a stamp near `u64::MAX` enters no arithmetic or walk, and a member whose clock runs far ahead
  holds nobody's settled frame back: the fault stays with it. Whether an entry is in effect yet is local timing, like an
  entry still in flight: a member settles nothing at or past a stamp before its own present passes it, by which time
  the entry is in effect there. `Refused { kind: StampAhead }` is raised once per author and admission, for admins (the planned
  admin wording is "held back: stamped ahead of this machine's clock", since a fast honest clock raises it too; no
  pe-app text shows it yet); it is never a fault. The held-back set follows the linked path: a refork voids its lost
  branch's held-back entries as `Fork` (alike at every member, whatever its bound), and a re-base clears and re-links
  it. A departed author's held-back entries stay until they come within reach; then the member filter decides them at
  their place, as at a member whose bound had them in effect already, so a bound only ever changes timing (a kicked
  player re-admitted below the stamp is an ordinary rejoin). `submit` refuses an own entry stamped past the bound (`SubmitError::StampAhead`). Tests:
  node_tests/stamp_ahead.rs (red before: an entry 15 s ahead was in effect at its frame on arrival).
- **A readmitted member's chain goes on past what it wrote while out** (the full review's recovery finding 1, at main
  3bdefa438). The member filter holds an entry whose author isn't a member at its place, and a readmitted member's
  later entries on the same chain are served. The replica's frame signatures name heads, and a head's seq names every
  seq below it, so the held places look like holes (entries missing below a head), and every later signature waited
  on them for the rest of the chain's history: the pairs never compared again. So the node declares the places it
  holds, by chain and seq (`EntrySource::held_on`, beside `voided_on`), and the replica counts each as a filled place,
  place by place (a held or void place never stands in for a missing one elsewhere on the chain, and a place both void
  and held counts once). The places are kept as ranges, past the held frames' trim. They are set and cleared wherever
  the filter judges a frame for the replica: in memory; at the link of an entry stamped below what the node keeps (a
  dark member's backlog, or what lies below a base taken while its author was out, judged by the base's own table); and
  at a re-run's read of the spill (a late kick holds entries served and trimmed before it came). A late `Admit` below
  the kept frames leaves the marks of trimmed frames until the re-run it starts reads them; the replica signs nothing
  above that change meanwhile. A re-base clears them with the fold and judges the frames again. **What remains** [I]: a
  base taken after the `Admit` but before the author's first entry above it. Its table has the author as a member and
  its heads stop before the kick, so what the author wrote while out reads as missing. Those entries lie below the
  base, so they raise `BelowBase` as any late entry there does, and the history fetch's base below them has the author
  out; until it lands, or if no member serves one, that machine signs nothing above them. Tests: node_tests/remove.rs
  (`the_places_a_readmitted_member_s_chain_holds_are_declared_and_outlive_the_trim`, `a_dark_member_s_backlog_...`,
  `a_base_taken_while_a_member_is_out_...`, `a_late_kick_below_the_kept_frames_...`), pe-app sim.rs
  (`members_go_on_comparing_past_what_a_readmitted_member_wrote_while_out`, real nodes and replicas), pe-replica
  restore.rs (`a_held_entry_below_a_readmitted_member_s_head_is_no_hole_and_signing_goes_on`, red on main: nothing
  signed past the held place, a stale hole at 30 s; `a_held_entry_served_after_all_...`).
- **Memory follows the disk: the trim** (pe-log trim ticket; world-chunks' log-trim design, reviewed by
  @engine-architect and @fable-reviewer; @coordinator-opus's rulings). Measured on main b0d28545b: 120 entries a
  second per author, about 760 B each in memory, so a member grew by about n x 330 MB an hour; nothing was ever freed.
  - **What leaves memory.** In each trim step, right after a frame's linked entries are appended to the spill, they
    leave the chain log and the per-entry indexes (by id, by seq, by arrival). Never a chain's linked head (the next
    entry links to it, and `h` reads its stamp), never a membership entry on the linked path (the fold below
    `kept_from` reads it), never an unlinked entry (it never reaches the spill), never a frame the spill doesn't cover.
    Without a spill nothing leaves.
  - **What a chain keeps below its floor** (the highest seq pruned): seq 1's nonce, the highest stamp through the floor
    (the back-stamp rule), and a (seq, stamp) checkpoint for the first pruned entry, every 256th seq, each entry
    stamped over 60 frames after the previous pruned one (an idle gap), and each over 300 frames past the last
    checkpoint (a slow author). A read from a checkpoint to any pruned entry so crosses no idle gap and at most 300
    frames (@engine-architect's M2, @neon-reviewer's High 1). And the highest pruned seq that a world has stepped
    (`ChainLog::served_floor`): what a member still did after it was taken out, before it heard of it, lies on its chain but in no
    world, and neither does a void entry. `entries_past` and `entries_past_from` go by this one, or a world that ends at a kick
    would count as lacking something for good, and nobody could be given a world any more. It's judged as an entry leaves memory, and
    again when the membership changes below what memory holds or the base moves: a kick by somebody who was away for longer than
    `keep_s` comes when what followed it has left memory, as if it counted. Then the log on disk is read back from the end of the
    membership to the chain's last entry before it (`Node::judge_served`, a few frames a tick). Until that is done, and for good
    where the log doesn't answer, all that was pruned of the chain counts
    [`a_kick_that_comes_after_what_followed_it_left_memory_still_ends_what_counts`,
    `what_followed_a_kick_that_turns_out_void_counts_again`].
  - **Intake below the floor.** Entries link in seq order, so the linked set is a prefix of the chain and everything
    pruned was linked: an entry at or below the floor is a copy or a fork, never a hole's filler. A lone one is
    dropped and counted (`AgreeStats::below_floor`) before any signature check, and charges no budget. Two different
    entries at one (chain, seq) there, in one message, are the author's `Equivocation` when two distinct copies each
    pass every check (shape, line, signature), checked at one place a message under the sender's verify budget, so a
    forged copy neither makes nor hides one; neither is kept. Raised, not forwarded: the member that still held the
    linked entry forwarded the pair when it found the fork, and one holding the proof alone acts through the split
    rule (@fable-reviewer). This also covers @engine-architect's Low on wants: a want at or below the floor is dropped
    with the entry.
  - **Re-base.** A re-base lowers each chain's floor below its head in the base, so what links above it is taken in
    again. The chain's high through the new floor is the base head's stamp, or none when the head isn't held: the
    joiner's rule for a head below its base, which main already has, so no new judgement (@engine-architect's M1).
    Checkpoints above the new floor go.
  - **A re-base the log on disk covers** (M3 A8; @engine-architect). A chain the log holds from the base on stays linked
    as it is: its floor stays, nothing of it is read back or asked for again, a range ask below the floor is still
    answered, and a re-run reads its frames from the log. Two things have to hold for a chain:
    - *It goes through the base's head.* Its first entry above that head is on disk and names the head as its
      predecessor. Pruned stamps are checkpointed after every silence over 60 frames, so that entry is found within 61
      frames of the base or at a checkpoint: at most about 61 frames are read for all chains together, plus one a chain.
    - *The log has no hole in it from the base on.* A re-base forward over entries this member never got leaves one in
      those chains, and a relink from below the floor counts as one. `LogKeep::whole_from` remembers both.
    Any other chain relinks from the base's head as above, and what this member lacks is asked of the others. What
    memory serves below a base goes to disk before a re-base forgets it, so a later re-base further back finds it.
    `Node::own_work_held` says, before a re-base to a given base, whether this member keeps all of its own work that no
    other present member holds: it can still be read, and the chain holds together, so the log has to reach back to the
    base wherever part of that work has left memory. If not, nobody can fill the gap in its chain, and it has to come back
    as a new member.
    *A fork's other branch* (`Node::leave_branches`). An author signed two branches, this member linked one, and it
    re-bases onto a world with the other: its own entry at the base head's place isn't that head. It goes over to the
    base's branch for good: what it linked of the chain leaves memory, what the log on disk has of it so far no longer
    counts (`LogKeep::left` keeps the place in the log), and the chain counts as holed there. So a later re-base below the
    fork links neither, but asks the others for the chain from there. The part before the fork goes with it, since
    nothing here says where the two part. Never for this member's own chains, whose heads it still signs on.
    *Known limit:* a branch that ends below the base's head shows no difference there, and stays. It takes an author who
    signs two branches and goes on with one of them alone.
    (Rows in `node_tests/own_chain.rs`.)
  - **A re-base in place** (M3 A8, 1c-4; S3 v1.34; `Node::rebase_in_place`). Where every chain held here goes through the
    base's head on it, and is whole from there on, nothing that is linked changes: all of it stays linked, served and in
    memory, and leaves by the trim as ever. What moves is the base: the starting table and heads, the fold (which starts
    again at the base and takes nothing in from below it), h, this member's signature pairs, and the refork cut-off.
    - The head is found on the path in memory, or, once it has left memory, by the first entry past it, read from disk: it
      names the head as its predecessor. That entry can itself be stamped below the base: a returning member's work leaves
      memory at once, its stamps being old [@world-chunks].
    - What is linked past a head and stamped below the base is told of (`BelowBase`), since linking passes it no more.
    - A chain linked short of its head goes on from the head, and counts as whole on disk only from the base.
    - Any other case goes the whole way as above: a fork at the head, a hole past it, a head the disk doesn't show, or
      entries stamped at or above the base on a chain short of its head. That forgets and links again all that memory holds,
      in one call: 0.14 s with 3 members, 0.55 s with 8, against 0.03 ms in place [V]. `AgreeStats::rebased` counts both ways, and why.
  - **What a re-base would lose** (`Agreement::lost_with`, `node/keeps.rs`). pe-app asks before any other world takes the place
    of the running one (divergence.md 4.5c), with what the running world is made of. For each chain it has further than the
    other world, what lies past the other's head has to be here, linked, and either in memory or on disk the way a re-base
    links through it, and stamped from the other world's frame on. A chain only this member's starting world names counts
    too, though the log has nothing of it. An action with no effect any more isn't missed, nor what somebody did after an
    admin's kick that is known here: the time of an action that isn't here can't be told, and the world of whoever has
    the kick would be refused for good. What this member's starting world names, one from before the kick, does count. So
    only somebody whose own world begins after the kick (it joined, or took a world, from a player who hadn't heard of it) can
    lose what the kicked player did before it, if the other world hasn't got that. (Rows in `node_tests/keeps.rs`.)
  - **A re-base ahead** (M3 A8, 1c-4), at or above `kept_from` and the last base, or anywhere if the caller says that the
    world is live (`rebase_live`): a world taken went live. The replica stepped all of it already, so only frames whose
    entries differ from what was served are reported as changed. On the whole way everything above the base links in that
    one call, whatever the tick's budget; below what memory served, what counts as changed is what links now and never did
    before; and what the base covers leaves memory as the trim would let it go. A membership entry stamped below the base
    that the base's world lacks is reported as a change of who is a member, though it was known before. (Rows in
    `node_tests/base_ahead.rs`.) The same call serves a machine's own world that goes on without what nobody can give any
    more (divergence.md 4.5): its heads name the last linked action below the frame on each chain, so it goes in place.
  - **Readers below the floor.** A range ask (`FetchRange`) is answered as before, from disk, by a range job: the
    spill's frames read upward from the checkpoint's stamp, skipping to the lowest stamp the first missing seq can
    carry, merged with what memory held when the ask came (so an entry pruned meanwhile is still answered), one entry
    a seq, the linked one. The jobs read at most 48 spilled frames a tick together (`SPILL_FRAMES_PER_TICK`,
    pe-replica's `RERUN_FEED_SPILLED`), askers in turn, 8 frames each, an asker's chains in turn; the answer goes
    once whole. One job per (asker, chain): an ask from the same seq or above it joins it and spends nothing (an
    asker asks its lowest gap and then the holes above it each round, and asks again next round), a lower one replaces
    it; jobs go at a re-base and when their asker leaves the present set (no honest path has a member that left
    ask for ranges). `AgreeStats::range_jobs`
    counts the open ones and `range_capped` the ticks the budget stopped one. The worst tick so adds at most 48
    frames of range reads to the replica's own 48 (its re-run feed, which pe-diverge's hold prep shares): at most 96
    spilled frames, about 1.5-2 ms [I: 594 frames took 9.36 ms in @diverge-eng's measure]. A by-id ask below the
    floor gets no answer; the asker's range ask fills it. `entries_past` reports one item past a head below the
    floor, at a stamp no pruned entry from that seq on is below (stamps never decrease along a valid chain), so an
    import errs toward lacking, and lists the entries still held below the floor beside it. A range below what the
    spill still covers gets nothing, as a no-keeper hole.
  - **Forks around the floor.** A fork is found by seq ([`ChainLog::next_at`]), so one just above the floor, its
    predecessor pruned, is found as a held one is; a refork there keeps the prediction at the floor entry with the
    pruned entries' high (@neon-reviewer's High 3). Branches are a fork only under a predecessor this member holds, or
    the linked entry it pruned at the floor (`ChainLog::floor_id`; a re-base sets it to what the base head links to)
    with the branches at the floor's next seq: two entries sharing a predecessor nobody holds are no fork, as on main,
    or they would void the chain's real entry at that seq, and differently by `keep_s` (@design-reviewer's and
    @engine-architect's High on the delta). When a seq's linked entry goes to the spill, every other branch
    at that seq leaves memory, a kept membership entry's included: final below `kept_from`, it is past the cut-off
    and never served, and the on-path membership entry is then alone at its seq (@neon-reviewer's High 4). It stays
    alone: such a spilled entry that stays held (a membership entry, or a chain's head) marks its seq as kept, and
    another entry arriving at that seq later with a made-up predecessor (no fork, so the fork rule never removes it) is
    dropped before any check, at intake and when the deferred queue admits it (an entry over its author's budget waits
    there and is inserted without the intake). A branch under the kept entry's own predecessor is a real fork: it goes
    through the checks, and past the cut-off the fork rule raises it once and drops it. Once the floor passes the seq,
    anything else still held there goes too (the backstop). Nothing is asked for by id at such a seq. Without
    it such an entry stayed beside the membership entry, and once the next seq was pruned the walk from the head left
    the membership entry off its linked path, out of the fold (@neon-reviewer's Medium on the landed trim).
  - **The refork window** (the design note's 5.4, draft 4l). No refork for a fork whose seq's linked entry is stamped
    below the later of (present less `REFORK_WINDOW_S`, 60 s, a protocol constant) and this member's kept frame. A
    copy past it is raised as `Equivocation`, its pair forwarded once by the member that found the fork, and dropped,
    never kept (a later re-base would otherwise relink through the lowest id). Once per member: the place (chain, seq)
    is remembered until the floor passes it (or a re-base), and a branch arriving there again, the forwarded pair
    coming back from the peers or one that waited in the deferred queue, is dropped before any check and never asked
    for by id. Below the floor a message carrying both copies is its own proof and is raised again where it arrives
    (not forwarded), at most once per peer's forward. Without the memory each returning copy was taken in as
    new, raised and forwarded again, a storm across honest members that never ended at a silent chain's head
    (@neon-reviewer's High on the landed trim: 2,631 equivocations in 10 s at n = 3 [V]). `NodeConfig::validate` refuses
    `keep_s` below the window plus 5 s. It caps how deep a cheater can force everyone to re-run; main had no cap.
    Two members' cut-offs differ by their presents, and for a joiner, or a member that took a world (M3 A8, 1c-4), until
    the window has passed since: nothing below its base reforks. A copy on such a boundary may split them, and the ladder
    cures it. That boundary is a stated case, not a row.
  - **`keep_bytes` does nothing today.** Under F6 nothing adds to `final_bytes`, so the byte cap never trims and no
    member's kept frame moves by it; nobody should count on it until it is rebuilt.
  - **What the trim doesn't bound:** entries never served are never pruned (back-stamped ones, a non-member's, and a
    losing branch until its seq's linked entry spills); nor is a chain's last entry before a silence, which was its
    linked head when its frame went to the spill (one per silence). A hostile author can still grow every member's
    memory at its rate budget, as before.
- **Pending, applied at its stamp** (S3 v1.20; before it, pending entries stamped below the final frame were never
  applied). A held entry no final cut includes yet is pending. The replica applies it at its stamp, like a predicted
  one ([`EntrySource::entries_at`]), and the first cut whose head passes it makes it final there; it is never part of a
  vote or a verdict before that cut.
- **The rate budget** counts every entry an author makes this member hold: received from the author or fetched, and held while
  pending, including those that end up void, with a small cap on pending entries per author. Only entries a cut this
  member is checking or finalizing names are solicited and pass without a token; entries named only by a vote's heads
  are not (section 4).
  - **It follows the world's frame rate,** so an honest player's per-frame inputs pass at any rate. World settings,
    the same on every member: `entries_per_frame` (3: two hands plus one for poses and other per-frame inputs),
    `extra_per_s` (30, for edits and governance) and `budget_slack` (1.25). The rate is `entries_per_frame × rate ×
    budget_slack + extra_per_s` entries a second, the burst half a second of it and the pending cap forty seconds,
    each at least today's floors (150/s, 60, 600). That is 255/s, 127 and 10,200 at 60 Hz, and 480/s, 240 and 19,200
    at 120 Hz. The cap was four seconds (1,020 at 60 Hz) until the friend test's stopgap (@coordinator-opus, agreed with @world-chunks). In K4's R3', before F3 S2, a member that fell behind
    stopped finality, and about 17 s later (at 60 entries a second) the other's entries filled its cap: it held none
    of that author's new actions and voided them at the recovery. With S2 the cuts trail a slow member, so the cap
    binds only once finality stands still (a dark link, a member that stops stepping) or a member lags by more than
    the cap's worth of the other's entries. At two hands' 120 entries a second, forty seconds of the rate lasts about
    85 s, past keep_s (70 s). The deferred queue is bounded by `defer_bytes` (2 MiB per author) before its count cap:
    an entry counts as its payload plus 200 B, and a hand entry's payload is 55-75 B, so the queue holds about 8,000
    of them, fewer than the cap [V, by code]. At that bound an entry later than the whole queue is dropped with no
    fault if its author stayed within its rate (`stall_drops`; the range refetch brings it back once finality moves),
    and refused, `RateExceeded`, if not. The costs: memory (per author, about 2.5 MB of held entries at the cap [I]
    and at most 2 MiB queued), a deeper re-step when a late entry lands far back (with S2, bounded by the slow
    member's lag), a joiner's longer fetch of each author's entries beyond the final cut (up to the cap), and the
    limits below. pe-app sends two hand entries per frame and paces its edit queue to at most one entry per frame on
    the same chain (@engine-architect). The world's rate is frozen for a session, so the budget never
    changes under a member.
  - **Today these are node defaults, not yet world settings.** They are `NodeConfig` fields, like
    `frame_tolerance_s` and the rest; nothing reads them from the world's config record (world-model 6.6) yet. Until
    pe-app builds its `Node` from the world config, every peer runs the same compiled defaults, and the connection
    guard refuses a different build. The wiring must land before members can run different builds or worlds can
    change the settings (@design-reviewer's Low 2; @engine-architect).
  - **Nothing is refused or dropped as an action** (v0.1.3 P2-2; S3 v1.24; the user's hard condition 1a; the
    coordinator's queue-bound ruling (c), after @fable-reviewer). This replaces the pending cap, the drops and the
    refusals described in the bullets after this one, which record what came before.
    - **No pending cap.** An author's entries beyond the final cut are never held back for their number, so a stall
      never stops its inputs. `RateBudget::backlog` (`backlog_s`, forty seconds, with its floor) is now only the
      leader's backlog cap (section 3) and the size of a few buckets; it caps nothing that is admitted.
    - **Waiting entries.** Over its author's tokens, a checked entry waits in the author's queue, in chain order:
      in memory up to `defer_bytes`, then on disk (`defer_store`: fixed-size segment files, `DEFER_SEGMENT_BYTES`,
      each removed with its last waiting record, the one being written too, never truncated in place: on Windows
      `set_len` on an append-mode handle is refused, which marked the store broken (@fable-reviewer's N1). The disk
      holds what still waits, never what passed through; a store that fails a write or read sheds everything past
      memory from then on, shown in `AgreeStats::defer_store_broken` and pe-app's log; a remove that fails, as on Windows
      while another process holds a just-closed file, leaves the file: it is tried again when the session ends, else
      left for the session folder's sweep, counted in `AgreeStats::defer_files_leaked` and logged once (S3 v1.25). Its
      bytes still count against the cap, and once live and leaked bytes reach it the store is broken as on a failed
      write), up
      to the author's **honest allowance**: what it can have made since its linked head here (or its admission), at
      the per-frame rate, plus a burst, up to the later of the present and the new entry's stamp, the stamp counted
      at most to the present plus `stamp_ahead_s` (section 2), so a far stamp buys no queue room (from the linked
      head, not the newest entry held: a flush
      arrives out of order, and a high seq taken in first would shrink the allowance and shed an honest backlog). The allowance is in stamps, never in
      arrival rate, and is not capped by the history kept: an honest member back from minutes dark brings minutes of
      entries. Ten minutes of two hands a frame at 60 Hz is about 72,000 entries, about 19 MB per author [I] (that
      is not `per_s × keep_s`, which is about 2.2 MB, roughly `defer_bytes`). All authors' waiting entries share one
      disk cap per session (`DEFER_DISK_CAP`, 256 MiB: it bounds a flood, since P2-4 measured an honest flush
      nearly all in memory), beside the entry log's,
      counted on the live segments' bytes. That bounds disk by live segments, not live bytes: a segment stays while
      any one of its records waits, so sparse long-waiting records pin whole 4 MiB segments: the worst case, one
      waiting record per segment, fills the cap with 64 records, after which the cap's shed order applies
      (@engine-architect's Low). Measured by P2-4 [V, pe-agree Sim, n = 3]: an honest flush of 35,040 entries (292 s
      of two hands a frame held, then sent at once) waits almost wholly in memory (at most about 1,100 entries,
      270 KB, under the 2 MiB `defer_bytes`); with 32 KiB of memory per queue at most about 960 records wait on
      disk, about 1.04 MB on disk against 0.24 MB live, a ratio of up to 37 while only a few records hold a segment.
      As a ratio that is large, but in bytes it stays near one segment per queue, far inside the cap, so compaction
      and smaller segments aren't needed for it.
    - **Shed past it, keeping the place.** Past the allowance, or past the disk cap, the newest end of a queue is
      shed. At the cap the author furthest over its allowance sheds first (one that has already gone past it, holding
      a shed hole, before one that hasn't; then by waiting entries over allowance), its newest entries, until the
      write fits; if it has nothing left, the arrival itself is shed. A shed entry's bytes go,
      and its chain keeps the lowest shed seq as a hole. Arrivals at or above it are shed too while it is set, so one seq per chain is enough. The hole is
      never asked on a timer: the range refetch treats it as the chain's head (holes below it are asked as ever), and
      asks the shed part only once the author's queue is below half its allowance, at most what there is room for,
      from the members it would ask anyway. Those answers wait and pay the budget like any entry.
    - **No exception for what votes name.** A cut a quorum's votes include can name a flooder's entries above a
      member's shed hole; the member links up to it through the room-based re-ask above, with no exception to the
      allowance. A single-chain flood at twice the budget reaches final frame 1164 (of 1200 at 10 s) at n = 3 and 4
      and 1032 at n = 2, with nothing refused [V]. An earlier stall at frame 744 for good was measured before the
      allowance counted from the linked head; a "needed" exception for entries other members' votes claim never fired
      once the author's own claim was excluded (a claim is recorded only above what this member has seen, shed
      entries included), and finality was the same with it forced off, so it was taken out (the coordinator's ruling
      after @fable-reviewer's N2 and @engine-architect).
    - **A player's input is never refused by its own budget.** `submit` signs a `Class::Input` entry even with the own
      tokens spent; other classes keep `OverRate` ("not signed yet, try again"). A chain past its rate can then be
      found implausible by the others, which removes nobody (the leader stops waiting for its claims).
    - **No backlog gate on the driver.** `backlogged()` is a diagnostic: pe-app signs every frame's poses however far
      behind finality is (the coordinator's ruling after @fable-reviewer: a thinned pose can drop a hit the player
      saw). A member cut off for a while brings about twice the backlog back that thinning left; catching up took
      19 s after 37 s cut off at 120 Hz, against 15 s thinned, and a member dark 3 s on a 20 % lossy link is level
      again by 12-16 s, against 10 s [V, pe-agree sims]: the ruled price of never thinning.
    - **`Wire::Entries` within 1 MiB.** Every answer and push carries at most 1 MiB of entry bytes (at least one
      entry), below pe-net's `L_msg` (2 MiB), which refuses a larger message for good (@shader-lang's audit L5).
    - **Known limits.** (i) In a shed hole, an entry held only by its author is lost if that author leaves first
      (only past the honest bound). (ii) v0.1.3 has no kick: a flooder stuck past its allowance leaves a hole in its
      chain, and P2-6's join guard holds joins on it until the session restarts without it.
    - **The consensus hash is v20:** no new setting (`pending_s` and `min_pending` are renamed `backlog_s` and
      `min_backlog`, with the same values), but what counts as a fault between members changes: a flood is never
      refused as `RateExceeded`, and nothing past a sender's check limit is dropped unchecked, so builds before and
      after it would judge each other's floods differently.
    - **Delivery, as measured (v0.1.3 P2-4; design note 7, tests 1 and 2).** [V] pe-agree's Sim, three members
      signing for 20 s over links that lose 10 %, duplicate 5 % and reorder within 200 ms (one seed with a 1 s spike
      every 10 s): every signed entry is final at every member, none void, shed, refused or a fault, and no member's
      horizon passes an entry it doesn't hold yet (checked every 100 ms; a mutation that lets an announcement lift
      the horizon over a hole fails it). A lost tail (an author's last 300 ms lost, then silence) is found through
      head announcements; a high seq taken first never moves the horizon past the hole below it. pe-app, two members
      of the ball pit for 120 s on such links (healed at 110 s): the same final log at both, each chain gap-free,
      every entry at its stamp, and the final root equal to a fresh replica's stepped from genesis over that log.
      Finality trails the present while the links are lossy: 95th percentile 0.45 s clean, 1.1 s with the jitter,
      1.3 s with the spikes, 4.4 s with the loss and 6.1 s with all of them. The loss's share splits by lane: 10 %
      loss on the protocol lane alone (votes, proposals, range asks) trails 2.4 s, on the action lane alone (entries
      and their answers) 1.25 s, and losses on both compound (4.4 s, not the sum). With no entry lost there is nothing
      to ask for again, so the protocol lane's 2.4 s is the view timeout after a lost vote or proposal, which M2's
      checkpoints replace. What remains after M2 is the action lane's share and the back-off on a lost ask, not
      measured apart here. pe-net's streams don't lose messages,
      so the test link is harsher than the transport. An honest 292 s flush (35,040 entries) is final everywhere
      58.8 s after it arrives, nothing shed. Through a 15.9 s finality stand-still at n = 4 (a 2 | 2 partition)
      every member signs both hands every frame at its present, and all of it is final afterwards with no void.
  - **The budget delays a valid entry but never loses it** (before v0.1.3 P2-2; superseded by the bullet above) (coordinator, on @fable-reviewer's; @design-reviewer's Low 1). Before, a refused entry left a hole in its author's chain
    that nothing fetched back: at 120 Hz a 3 s stall's flush (720 entries into a burst of 240) cut the member off for
    good. Now:
    - **Defer, don't refuse.** An entry that passes every check but is over its author's budget waits in the author's
      queue, in chain order, capped at the pending cap in entries and `defer_bytes` in bytes. It is admitted as the
      budget refills (and, with the old relay on, relayed only then). While an author has entries waiting, a new one waits behind them. A full
      queue makes room by dropping its latest entry, with no fault (the refetch brings it back); only an entry later
      than all of them is refused, `RateExceeded`, the one fault the budget reports, and only if the author made its
      entries faster than its rate. Waiting entries are never named in a vote's heads, since only held entries are.
    - **A full queue in a stall is no fault** (F3 K2, @coordinator-opus). While finality stands still, an
      honest author's entries pile up beyond the final cut until the pending cap and then the queue are full, however
      slowly it made them: pe-app never holds hands (F3 S1), so a receiver whose finality trails about 150 s at 60 Hz
      (17 s with the four-second cap) gets there. The rate is read from the stamps, not from arrival, since a flush
      after an outage arrives at once whatever rate it was made at. If the queue's entries and the new one hold no
      more entries than `per_s` times the span of their stamps (from the queue's earliest, but no earlier than the
      final cut's frame, up to the new one's, capped at this member's present) plus the burst, the new entry is
      dropped with no fault and no `Refused` event (`Node::stall_drops()` counts it), and the range refetch brings it
      back. An author that packs more entries into its stamps than its rate allows is refused as before. Before the
      first tick (no present) nothing is excused. [V, pe-agree sim, n = 2,
      60 Hz, two hands a frame, member 1's messages held 25 s, the four-second cap] Before: 2,060 blame events. After:
      none, 994 stall drops. Not changed by it [V, the same run, with and without]: 2,584 (2,503 with K8 too) of the
      author's entries end void as `Late`, because the overflow's entries come back by range only after the cuts have
      passed their stamps.
    - **An outage's backlog is admitted outside the token budget** (F3 K8, @coordinator-opus). At the
      token rate a 10 s outage's flush waited about 2.8 s in the queue, and each tick's batch rolled the receiver's
      replica back by the outage's length: both machines went 6.2-6.6 s without a view at 500 balls
      (@engine-architect). Now, on the first arrival from a peer after silence longer than
      `outage_silence_s` (the outage mark, section 3), the member also sets that author's outage allowance: the
      silence's length as it measured it, times the author's `per_s`, less the burst (the tokens refill by up to that
      much over the silence, so together they never pass the rate, however often an author goes quiet), at most the
      pending cap. The silence is the shorter of the link's (nothing heard from the peer) and the author's budget's
      (no entry of its checked against it, relayed ones included): at n >= 3 an author that keeps sending through a
      relay while silent on this link has had its rate meanwhile, and gets no allowance for it (@design-reviewer's
      Medium). An author none of whose entries has been checked against its budget yet gets none
      (@world-chunks). An entry stamped below the mark takes the allowance while there is any, and a
      token only then, so the tokens stay for what the author does now (M3 A8, 1d)
      (`Node::outage_admitted()` counts it). The pending cap
      still applies, and past the allowance the normal budget and the stall rule above do. The bound is this member's
      own measure of the link, never the author's claim: a member that goes quiet and then floods gets no more than it
      could have sent at its rate meanwhile, stamped before the mark. Local, with no wire or consensus-hash change.
      [V, pe-agree sim, n = 2, 60 Hz, S1's floor, the four-second cap] A 10 s outage's backlog waited 2,780 ms after
      the flush before, and 30 ms after. A 25 s outage: 77 stall drops and over 3 s before; none and 2,150 ms after
      (past the pending cap the rest waits for finality). Neither run voided anything.
    - **A backlog that comes first by another path** (v0.1.3, B2 of the 40 s dark member; @fable-reviewer's form,
      coordinator's ruling). At n >= 3 the links of a returning author need not come back together, and a member
      whose link comes back later is sent the backlog first by one that already has it (relayed, or in a range
      answer). An entry of author A that arrives so, while A's own link to this member has been silent longer than
      `outage_silence_s`, and is the first of A's entries checked against its budget for longer than that, also sets
      A's mark (raised to the arrival's frame) and its allowance, from the gap since A's budget was last used: the
      same bound as above. The allowance only rises: a later, shorter gap (a stall on the relay, a fetch retry
      0.5 s on, or A's own link coming back, which reads only the time since the relayed entries) never cancels what
      is left, and a longer one (A going dark on every path later) raises it to its own measure (@fable-reviewer's
      and @neon-reviewer's must-fix). (S1 finding 1) A new silence of A's link doesn't cancel it either: a gap just
      past `outage_silence_s` right after a return once replaced what was left with its own small allowance, so the
      backlog went at the token rate [V: 7,521 replaced with 0 at a 310 ms gap in @shader-lang's one-way-out run, the
      backlog then drained at about 200 frames a second; I: the 14 s drain on one member of the earlier timed run].
      So the allowance is never more than one silence at A's rate, less the burst, and what is admitted on it in all
      is at most the silences at that rate. An unspent allowance stays until it is spent, on entries stamped below
      the mark only: that buys A a choice of when, never more than going quiet that long would (@engine-architect).
      An author that only pauses on a live link (an idle hand, an agent, a sparse clicker) gets neither: its link
      carries its votes and progress, so it isn't silent,
      and its entries are sampled for lateness as ever. An author still sending through a relay keeps its budget's
      clock fresh, so it gets nothing either (@design-reviewer's Medium holds).
      *Known limit (@fable-reviewer):* "A's own link" is what this member hears directly from A; a relayed message
      doesn't count. An author that reaches this member only through a relay is silent for the whole session, so each
      pause of more than `outage_silence_s` in its entries sets its mark, and its entries for about a link delay after
      it go unsampled for lateness (sparse entries not at all), so this member's cut lag doesn't see that path. It is
      never deferred or given more than its rate. The clean rule ("nothing of A by any path") would need A's silence
      noted when any of its messages arrives; not built. [V, pe-app's ordinary 40 s row, member 2's link to member 1 back 2 s after
      its link to member 0] Before: member 1's allowance was 0, and its queue for member 2 held 4,328 entries at 46 s
      and drained until 70 s; at 46 s it held 1,447 pending against member 0's 5,928. After: it holds the same as
      member 0 by 46 s. Local, with no wire or consensus-hash change.
    - **Known prototype limit: a long stall voids the overflow** (@coordinator-opus, ruling (a)). Past
      the pending cap and the queue (about 18,000 of one author's entries beyond the final cut at 60 Hz: the 10,200
      cap and about 8,000 queued under `defer_bytes`), the author's further entries are dropped, come back only after
      the cuts have passed their stamps, and end void as `Late`. Entries still in the queue are lost too, sooner: the
      leader's cap waits for a chain's claimed backlog only for that backlog at the author's rate plus 1 s, so once a
      stall passes the pending cap, a slow leader's cuts pass the queued entries' stamps and void them as late (R3',
      coordinator; a fix that holds the cap for them deadlocked and was reverted, section 3). The cap
      fills after a finality stall of about 85 s at 60 Hz with two hands moving (120 entries a second), about 170 s
      with one; with the four-second cap it was about 8.5 s and 17 s. Old hand poses are harmless to lose. A grip is
      not: **a grab made during such a stall can be undone** when the final order replaces the prediction. The fix, a
      leader that caps its cut below an author's entries it saw but dropped (as it does for heads named by votes),
      waits until after the friend test, after @world-chunks's read. An outage under the 30 s close doesn't come near
      it: about 3,600 of two hands' entries at 60 Hz, against the 10,200 cap. With the four-second cap the 10 s
      blackout reached it only because the receiver then fell about 24 s behind working through a token-paced flush,
      and the allowance removes that [I, until @engine-architect's k8-inproc rerun].
    - **Known prototype limit: a claimed backlog can hold cuts back longer** (@world-chunks). The leader
      waits for a chain's claimed backlog for that backlog at the author's rate plus 1 s, at most the pending cap's
      worth (section 3, "The leader caps its cut"): up to about 41 s with the forty-second cap, against 5 s with four.
      A claim that only a vote's heads make is dropped once its range asks run out unanswered, so it ends sooner: a
      claimed backlog nobody sends held the cuts back at most 1.7 s at 120 Hz, with either cap [V, debug,
      `a_claimed_backlog_never_sent_holds_cuts_back_once_and_only_for_the_wait`, seed 91]. A gap below an entry the
      member has checked is never given up, so an author that sends one entry far ahead and withholds the gap below it
      can hold the leader's cuts back for the whole wait, about 41 s, once per chain until the gap is filled [I, by
      code]: liveness only, never safety. Fine between friends.
    - **Checks are capped too:** per sender and author, twice the rate, with a burst of twice (`CHECK_BURST_S`, forty
      seconds of the rate, + burst; the old pending cap's span, its own constant since v0.1.3 P2-2). Since P2-2 an entry
      past it is not dropped: it waits unverified in its SENDER's queue (never counted against the author it claims,
      which could be a forgery) and is checked as that budget refills, so a flooder delays only its own sends. Past
      the sender's bound (`UNCHECKED_BYTES`, 4 MiB [I]) the newest is shed with no hole recorded, since its author is
      unproven; a real author's chain still shows the hole through its head announcements (P2-3) and the range
      refetch, which asks a target only while its unverified queue is below half the bound. Before P2-2: past it an
      entry was dropped unchecked, with no fault, so a flood couldn't burn a peer's CPU on signatures. An entry
      dropped unchecked raises nothing, so its gap shows only once a later checked entry or a vote's heads name a seq
      past it; that works while the author votes (@engine-architect's nit). With the forty-second cap
      the burst is about 21,000 signatures at 60 Hz, about 1 s of CPU [I]: fine between friends, not for an open
      session, which needs a smaller cap or S5's overflow journal (@world-chunks).
    - **Range refetch.** For each chain with a hole (a seq beyond its linked head seen, in a checked entry or a vote's
      heads, and the next one neither held nor waiting) that has lasted 150 ms, the member asks for just the gap,
      `FetchRange { author, chain, from_seq, count }`, of the author first and of everyone on a retry, with the retry
      doubling. The wait keeps an entry merely reordered in flight from being fetched twice; a gap that moves (the
      chain still growing) restarts it. The answer is charged to the budget like any entry. Refusals, unchecked drops
      and network loss heal the same way.
      - **When an ask is made again.** In play after 0.5 s, then 1, 2, 4 and 8 s. For what was missed during an absence, a
        gap that starts more than 5 s below the author's outage mark (`MISSED_MIN_S`), after 2 s and then every 4 s
        (`MISSED_RETRY_NS`). A gap starts at the chain's last entry here, or with nothing of it here at its author's
        admission. The answers are many and long and queue up on the way, so an ask made again after 0.5 s brought the same
        entries twice. Measured in pe-net's core test for two minutes missed, one run each [V]: on a line of 100 KB a second
        with 150 ms and 1 % loss 145 s instead of 227, on an ordinary one the same.
      - **Serving is budgeted** per requester, at one author's rate and burst across all the chains it asks for:
        an answer is cut short to what the requester's bucket holds, and the requester asks again. A member asking
        over and over, for any chains, gets back about one author's stream in all (measured [V]: 1,199 entries in
        2 s across three authors' chains against a bound of 1,200, where 512,000 were asked for; @design-reviewer's
        Medium 2 and later Low 1). An honest requester recovering from its own stall
        asks each author for its own chain first, and each server keeps a separate bucket for it. Answers go on the
        Action lane: they are signed entries, as urgent for their author as live ones; if contention shows in a
        measurement, the fix is pe-net's order within the lane, fresh before refetched (@engine-architect).
      - **And only as much is on its way as the link carries soon** (S3 v1.35, `Agreement::answers_owed`). The driver
        says after each tick how many bytes of answers each player hasn't got whole yet, those on a stream already
        among them. Over 64 KB (`ANSWERS_OWED_MOST`), that player's `FetchRange` and `FetchEntries` go unanswered,
        and an answer being read from disk waits; an answer just given counts at once. The asker asks again, and an
        unanswered ask costs it nothing of the allowance above. Live entries are never held back. Without it a player
        back from two minutes asked for the same entries again before the answers were there, each time cut
        differently: the queue to it reached 22 MB in an ordinary session, seven eighths of it repeats, and
        nobody settled any more.
      - **A vote's heads are a claim, not evidence.** Only a checked entry, which only its author can sign, raises
        what a member knows of a chain for good. A seq named only by a vote's heads is asked for, and forgotten once
        its asks run out unanswered (five, about 15 s, or 18 s for what was missed during an absence); that voter's claims on that chain are then ignored
        for 10 s
        (`CLAIM_AGAIN_NS`), or until the chain's checked seq reaches the forgotten claim. If the voter still makes the
        claim after that, it is asked for anew. An honest voter may have had no room to answer (above), and when a player
        left while another was cut off, one voter alone may hold the end of its chain and its `Leave`. Ignored for good, as
        it was, that voter could never bring them: the one who came back waited for the player who had left, and nothing
        settled for it any more [V: an ordinary session, read from the stuck game's memory]. At most four chains per
        author are tracked from votes alone, given-up ones included, so fabricated chain ids can't grow the maps
        (@design-reviewer's Low 1). Measured [V]: a claim of seq 2^60 on an honest chain is asked for 13 times
        (one ask, then four retries to three peers) in each round, so at most every 25 s or so.
    - **Filling a hole is exempt from the pending cap**, though not from the tokens: an entry that extends the linked
      head while entries beyond it are held. Otherwise a cap full of entries behind a hole could never drain. A hole
      fills once, so an author's held entries stay within about twice the cap.
    - **Pacing at the author.** `Node::backlog()` is the author's unacknowledged backlog: its own entries beyond the
      head a quorum holds, counting itself and, for each other member, the head of the author's chain that member's
      latest verified vote names (at least the final cut's). Entries younger than the vote cadence plus the timeout
      floor (0.4 s at the defaults) aren't counted, since no vote can name them yet, and nothing is counted until a
      quorum's worth of peers have named the chain once (the session's first cut lag). While the backlog is over the
      burst (`Node::backlogged()`), pe-app thins its hand entries to F3 S1's 30 Hz floor, and sends every grip change
      (coordinator); more would be refused or void as late. Edits and other inputs are never held back
      this way. pe-agree itself never re-sends an entry; a transport that buffers
      across an outage flushes at once, and the queue and the refetch absorb that.
      - **Not the entries beyond the final cut** (`Node::unfinal_own()`, kept as a diagnostic): that grows with the
        cut lag, about 400 entries at three a frame and 120 Hz with the lag at its 1 s cap, over the burst of 244, so
        it paced healthy members (@design-reviewer's Medium 1). Measured [V, 2 seeds, 8 s]: the old rule would pace
        880 of 960 frames per member, the backlog none. Votes name heads beyond the cut they vote on, so the backlog
        doesn't grow with the lag. It does grow during a view change with no votes: past the grace plus a burst's
        worth of entries (about 1.4 s at two hands and 120 Hz), hand entries pause until votes resume.
      - **Only the return path is allowed for.** On a slow link a peer's votes name the author's entries a round
        trip late, so with only the grace the backlog counted entries in flight, and a member was paced because the
        other member's link was slow (@item:primordial-engine/pe-agree-on-a-slow-not-stalled-link-backlogged-r). For
        each other member the author now also allows that member's ack delay, less how late that member reports the
        author's entries arriving against their stamps (its latest lateness report, at least 0). What is left is the
        return path and the vote cadence. The ack delay is the least of that member's latest 32 samples, each the time
        from an own entry to the first vote of that member naming it. A stall takes no samples (no vote names anything
        new), and its flush's one outsized sample is outvoted, whatever the outage's length (a 10 s time window let a
        10 s outage age the earlier samples out). The backlog is then the (q - 1)th least of the members' missing
        counts. Entries that reach a member late against their stamps still pace their author: they would be void as
        late or cost abstentions.
      - **Near the pending cap.** The author also paces once its own entries beyond the final cut are within a burst of
        the pending cap every receiver holds per author (`Node::near_pending_cap()`; 10,200 at 60 Hz and 19,200
        at 120 Hz, 1,020 and 1,920 with the four-second cap these measurements used). Past the cap, receivers defer
        its new entries (2, the queue), so they can't hold the cuts that name them and can't vote, and a finality
        stand-still feeds itself. Found with A unpaced on a slow return link past the lead's clamp [V, sim, 60 Hz,
        B -> A +1.2 s, no lead, seeds 301-312]: A reached B's cap about 8.5 s into the no-lead stand-still, and
        finality stood still 21.5 s on 4 of 12 seeds, against at most 8.4 s while the old rule happened to pace A
        (control: with `pending_s` = 30, at most 8.4 s). At the lag cap a healthy member stays far below the cap
        (about 400 entries against 19,200, or 1,920 with four seconds, at three a frame and 120 Hz), so only a long
        stand-still gets here.
      - Measured [V, pe-agree sim, n = 2, 60 Hz, two hands a frame, 30 s, seeds 301-302, B -> A one-way +D, A -> B
        fast]. Before, with no lead: A (the fast uplink) was paced on 748-890 of its 1,800 frames at D = 1.2 s and
        383-562 at 0.9 s, B on 724-750 and 481-576; at 0.3 s neither. With B stamping D + 0.1 s ahead (pe-app's case):
        A on 640-970 and B on 660-750 at 1.2 s. Now: with no lead, A on none at 0.3 and 0.9 s, B on 526-577 at 0.9 s
        (its entries arrive late); with the lead, neither at 0.9 or 1.2 s. With no lead at 1.2 s, A is paced only near
        the cap, on 0-223 frames, and the stand-still stays within 8.4 s (seeds 301-312).
        Since v0.1.3's leader rule (section 3, "The timed-out views since the parent count at once") this
        stand-still is gone: at most 1.2 s on all 12 seeds, with or without the progress cap, and A never nears the
        cap [V]. The guard stays as defense in depth; no n = 2 scenario under the current rule is known to reach the
        cap, so its control runs the leader rule from before v0.1.3 (a test-only mutation), where it still bites
        (4.8-6.1 s stand-stills, A paced near the cap on 10 of 12 seeds). If none turns up, the guard may be removable.
      - Residuals: a stall is told an ack delay later. On the 1.2 s link with B's lead, a 4 s stall of A's uplink paces
        A from about 2.7 s into it (the grace, the ack delay and the burst), on 84-89 of its 240 frames. A link that
        turns slower for good paces its author until 32 slower samples replace the faster ones (about 3-10 s of
        votes). A transport that drains a long stall slowly would have its acks of the drained entries sampled with
        their age, and over 32 of them lift the allowance until fresh samples replace them (the sim flushes at once,
        so this is [I], not measured). Lateness reports are unsigned hints. A peer that under-reports makes the author
        pace less, which costs the author voids (its entries void as late). A peer that over-reports drives the
        author's allowance for it to 0 and can pace the author on that peer's slow return path, as delaying its votes
        already could; at n >= 4 the (q - 1)th-least selection means one member alone can't (@design-reviewer's Low).
    - Measured [V, pe-agree sim, 120 Hz, two hands a frame, seeds 31-33]: with pacing, stalls of 1, 3 and 10 s give no
      refusal and no fault, and the member's entries are final again from the stall's end. In every stall run, paced
      or not, every peer's copy of the member's chain links through every entry it made up to 2 s before the end
      (asserted: nothing is lost; @design-reviewer's Low 3). Unpaced (seed 31): a 3 s
      stall gives no refusal and no fault; a 10 s stall gives 31-34 refusals per peer, and the entries are final
      again 7 s after it. A flooder at twice the budget gets about 1,500 of its 9,600 entries final in 10 s.
- **Retention.** Final entries are kept from the later of the driver's Cv frame and a cap: the one-minute divergence
  bound plus a margin, as a duration converted with the world's SimRate, and limited in bytes. `kept_from()` says
  where the log is complete; below it `entries_at` answers "not kept", never an empty set (coordinator).
  `void_reason(entry)` (S2 v1.6) gives the reason a final cut voided an entry for (back-stamped, after a leave, last
  member, the membership rules), kept as long as the entry's frame is kept; `None` for an entry no final cut voided,
  and never `Late` (S2 v1.15).

## 3. Cuts (pe-agree): the v0.1.4 record, and what of it is still in force

**The vote went with M2 F6.** This section describes it as it was in v0.1.4, in the present tense of then: quorum, views,
proposals, voting, the lock, certificates, timeouts, two-chain finality, verdicts at a cut, and everything a leader or a
voter does. What took its place: frame signatures (divergence.md 3), the settled frame, and membership by stamp. Apart from
the rules below, nothing in the code follows this section any more, and nothing new may be built on it.

**Still in force,** each marked *(in force)* below:

| Rule | What it does now |
|---|---|
| The quorum's formula, `q` (`pe_seams::agree::quorum`) | How many must attest a script's new version before it runs (logic.md 6.2a). In `Node::backlog`, how many others have to name an own entry before it no longer counts as backlog, which paces hand entries. Nothing else is decided by `q` |
| The frame tolerance (`frame_tolerance_s`) | How far past the present a frame named in an announcement or in `Progress` counts |
| How far ahead an entry may be stamped (`stamp_ahead_s`, section 2) | `submit` refuses an own one past it, and another's takes effect only once the present comes near |
| The grid (`cut_interval_s`, `NodeConfig::cut_every`) | Where the replica takes roots and keeps states, and what the signature interval is rounded to |
| How late each author's entries arrive (`Lateness`, `cut_lag_frames`) | Reports to the author, in `Progress`, for stamping ahead; how long a silent link's gap may last before others are asked. No cut lags any more. The cap (`cut_lag_cap_s`) also says how far past the present a claimed head counts |
| The outage mark and the outage allowance (`outage_silence_s`) | What of an author's backlog is taken in at once after a silence, and kept out of the lateness samples (sections 2 and 5) |
| Implausible chains, and the flag for `halving_keep_s` after the last one | Shown to admins only (`Agreement::implausible_now`). Nobody is waited for or skipped because of it |
| The order within a frame | As it was |
| `Progress`, once a cadence | The stepped frame, the sender's receipts of each chain (`Leave`, the disk log and `not_heard` read them), and the lateness reports |
| The settings record and `consensus_hash` | As it was. Fields only the vote read stay in the record, so its format holds |

The per-author rate budget is in section 2, and what counts as a fault in sections 2 and 5.

- **Quorum.** *(the formula: in force)* `t = floor((n-1)/3)`, `q = floor((n+t)/2) + 1` (`pe_seams::agree::quorum`). Safety against one
  Byzantine member needs n >= 4 (model: bound-n3-byz); at n = 3 the rules tolerate crashes and author faults.
  - At n <= 3, t = 0, so a single member's timeout for a later view moves the others on (the catch-up rule,
    section 4). That's right for M1: n = 3 tolerates crashes and author faults only, and a crashed member sends
    nothing. A stricter threshold would wedge n = 3 with one member crashed. Under a faulty member it could livelock:
    the member could push the others ahead up to 16 views at a time, each forcing an immediate timeout
    (@design-reviewer).
- **Views and proposers.** Views 1, 2, ... are led in a rotation seeded from the line id. A silent or faulty
  proposer is skipped by timeouts. **Proposer choice: leader reputation** (DiemBFT v4 with a window of one; coordinator, by measurement in models/cuts/tools/leader_sim.py): rotation, skipping the leader of the latest view
  that timed out. **It is derived from the chain the proposal itself certifies** (option (b), @design-reviewer, as DiemBFT v4 does): the blocks final within the parent's certified chain are its ancestors up to
  the highest one whose child in that chain came in the very next view, and a view between two consecutive final
  blocks' views had no certified block, so it timed out. Proposer and voters compute the leader from the same data,
  whatever each has committed itself, and a voter refuses a proposal from anyone else (model: committed_in and the
  voter's leader check). Since v0.1.3 the whole certified chain counts, committed or not (below, "The timed-out
  views since the parent count at once"; model: leader_on). Keep-while-good was rejected: at n = 2 its votes cross the
  slow link twice per view (600 ms against 300 ms with a 150 ms member) and it never finalizes under a timeout below
  that; rotation alone collapses with a crashed member (2.1 cuts/s at n = 3). Model: leader_in, control ctl-skipall.
- **The reputation window is `n - quorum(n)` leaders** (coordinator, M2 S1/S3,
  @item:primordial-engine/m2-s1-s3-agreement-at-3-8-players-open-internet-h): the leaders of the latest `n - q`
  timed-out views, at least one, newest first; per gap between two consecutive final blocks, the leader of the gap's
  last view. The leader is the first member from the rotation's that isn't in the window. `n - q` is as many members as
  may crash with the rest still a quorum: 1 up to n = 5, so the rule above is unchanged there, and 2 at n = 6-8. A
  dead leader times out once before it enters the window, or twice when two dead leaders fall in one gap (adjacent in
  rotation): only the gap's last view's leader enters, and the other enters when the rotation brings it round again
  (@chunks-reviewer's Low on de73476b). Measured [V, pe-agree sim, `node_tests/scale.rs`],
  two members down at n = 6, 7 and 8, the longest finality pause from 6 to 20 s: 120-130 ms, against 570-1,000 ms again
  and again under the window of one (the two dead leaders took turns), and 110-130 ms healthy. A removal (agreement.md
  8, `Remove`) takes a dead member out for good; the window covers the seconds before it and a member that is slow but
  alive, which no removal catches. Model: `rep_window`, rows n6-silent2-live, n6-silent2-live-o2 and n6-silent2
  (models/cuts v1.1). There is no control for the window's size: the rotation comes round to the dead leaders a second
  time only past the model's six blocks, so the model checks the rule is safe and live at n = 6 with two silent, and
  the sim measures what it saves.
  - The consensus hash is v10: no new setting, but at n >= 6 builds before and after it pick different leaders, and a
    voter refuses a proposal from any leader but its own rule's.
- **The timed-out views since the parent count at once, and the window is two at n = 3** (v0.1.3, the coordinator
  after @fable-reviewer; the seed-71 stall). Before, the window changed only when a gap committed. At n = 3 (window
  one) a dark member and an honest one whose view timed out (its backlog cap below its parent's frame, so it proposed
  nothing) then took turns in it: once the honest one entered at a commit, the leaders ran 0, 2, 2 with member 2
  dark, no two views in a row were certified, and the two-chain rule never committed again [V, pe-agree sim: no final
  cut from 20.5 s to 45 s; core test `at_n3_a_capped_leader_in_the_window_never_stalls_the_line`: none from 4 s to
  34 s]. Now:
  - *Stated by the chain* (ruling (A)): the leader of view v on parent p folds into p's own window every view
    strictly between p's view and v, in order, each one's leader (derived from the window as it stood) entering in
    turn. None of those views has a block in this chain, so each timed out (a proposal whose parent isn't from v - 1
    carries v - 1's timeout certificate). p's own window is the same fold along p's whole certified chain, committed
    or not (@fable-reviewer's F1: from the committed window, a dark member and one capped from the start still
    stalled, since the gaps in p's uncommitted part didn't count). A gap in an uncommitted chain is weaker evidence
    than one between final blocks (the skipped view may have had a block on another branch), but wrongly skipping an
    honest leader costs a few views, against a stall. It stays a function of (v, p), and the window doesn't move at a
    commit. Only a gap's last 1,024 views are folded.
  - *Two at n = 3*: with both the dark and the capped member in the window, the third member leads every view and
    two certified views in a row commit. At n = 4 and 5 one stays: their rotation always has two honest leaders in a
    row with one dark and one capped member.
  - Rejected: having a capped leader propose its parent's cut again, so its view is certified. Outside an epoch's
    end the cut check refuses it (FrameNotAbove), the node skips such a cut at finality (its `final_block` would then
    lag the core's commit), and reporting it would give the replica a second CutFinal for one frame.
  - *Two leaders in one view.* Since the leader depends on the parent, a view can have two: one member on view
    v - 1's block (it saw that block's certificate) and another on an older block with v - 1's timeout certificate
    (models/cuts, `two_leaders_in_one_view_at_n4`). That is not a bug: safety holds because each member votes once
    per view and quorums overlap, never because a view's leader is unique. At most one of the two proposals is
    certified.
  - The consensus hash is v22: v17 changed no setting, but builds before and after it pick different leaders and
    window sizes; v18 makes no entry late (P2-1), v19 adds the head announcements (P2-3, section 4), v20 makes
    admission never refuse a signed entry (P2-2), v21 adds the frame signatures (M2 F1a) and v22 adds the ranged
    catch-up's messages (section 4). A build
    from before any of them and one from after refuse each other's genesis records.
- **Cadence.** A proposer names any frame above its parent's (not a frame fixed by height), so one cut catches up
  after a stall and a link whose round trip exceeds the cadence doesn't fall behind without limit. Proposals come on a
  cadence that is a duration in the world's settings. A cut includes, for each author, its chain up to the head it
  names, all stamped below its frame; it extends its parent's heads. An entry a cut covers that is stamped below the
  parent's frame takes effect at its stamp (S3 v1.20; it was void as late before).
- **The cut grid** (@engine-architect). *(in force)* Every cut's frame is a multiple of the world's cut interval
  (`cut_interval_s`, 0.1 s) in frames at the world's rate (`NodeConfig::cut_every`: 6 frames at 60 Hz, 9 at 90, 12 at
  120; at least 1), counted from frame 0. The leader names the latest grid frame at or below its present less the lag,
  and proposes only when that is above the parent's; a voter refuses a cut off the grid (`Reject::OffGrid`), and its
  view times out like any refused proposal. The replica takes live roots and keeps keyframes on the same grid, so
  every vote reuses the live root instead of re-stepping from a keyframe: pe-app gives the replica
  `NodeConfig::cut_every` as its `cut_every`, so one function decides both grids (@engine-architect). Rounding down adds up to one interval less
  a frame to the lag. A cut may still skip grid frames (one cut catches up after a stall); the grid fixes where cuts
  can fall, not that each grid frame gets one. The cadence (`Timing::cadence_ns`) stays the floor between a block
  and its child's proposal; with the interval at least the cadence, the grid is what spaces cuts.
  Measured [V, pe-agree sim, 4 members, two hands a frame, 5 s]: every final cut on the grid at 60, 90 and 120 Hz
  (40-41 final cuts each); a member running a 0.15 s interval against the others' 0.1 s has its off-grid proposal
  refused, and the line stays live (41 final cuts in 6 s, all on the honest grid).
- **The frame a voter accepts:** above its parent's frame, and at most the voter's own present frame plus a small
  tolerance (a world setting). Never a bound relative to the parent (@design-reviewer, coordinator): with one, a 10 s stall would need dozens of cuts to catch up. The upper bound stops a proposer naming
  a frame in the voters' future, which would void as late every honest entry stamped below it but not yet sent. The
  model checks that frames rise and that lateness is measured from them (ctl-noframe); it has no clock, so the
  future-frame bound is a harness test: a proposal whose frame is beyond the voters' present plus the tolerance gets no
  honest vote.
- **The frame a leader names: its present minus the cut lag** (coordinator, @fable-reviewer). A leader that names its own present voids as late every honest entry still in flight with a stamp
  just below it (measured: 19 honest entries void in 4 s at n = 4 with 5-30 ms links). The lag starts at 0.25 s and
  then adapts: the larger of the largest lateness sampled over the 3 s before the present (one value per frame, so
  the window is 3 s however many members send; v0.1.2, @coordinator-opus, 2026-11-30: with input delay 0 by default,
  app.md 3.2, a spike's entries arrive late by the whole spike) and the 95th percentile of how late other members'
  entries arrive at this member (the frame of the arrival
  time pe-net hands to `receive`, against the stamp; an entry that then waits in its author's queue, over the token
  budget or the pending cap, is sampled as of its arrival, not when it is taken in: a receiver's own deferral is no
  lateness of the author's, coordinator), plus a margin, clamped between a floor and a cap (world settings, in seconds; defaults
  0.05 s, 1 s, margin 0.05 s). Members need not agree on it: the cut carries its frame. Past the target, a slow
  member stamps its own entries ahead (the author's side, pe-app; app.md). The other members report how late its
  entries reach them (`own_lateness`, below), and it stamps ahead by the excess, `lead = delay - target + margin`.
  The target is a setting at most the cap, 0.1 s by default: receivers can't afford to re-step a second of a slow
  member's input every tick (measured by @engine-architect: under a 1 s target a receiver's view was published on
  583 of 1,800 ticks), so the slow member pays its excess as its own input lag (@coordinator-opus,
  after the user's thin-link rulings). Its input lags by the lead but is never voided, up to the lead's clamp
  (app.md). Past the clamp its hand entries void as late and its edits go to pe-api's re-send backstop. Harness
  property: no honest entry is voided while every link's delay is below the lag minus the margin.
  - **The cut floor** (v0.1.3; coordinator after @fable-reviewer and @engine-architect,
    @item:primordial-engine/pe-agree-one-hostile-member-at-n-4-can-stall-the). The lag moves a leader's cut back no
    further than the first grid frame above its parent, as long as a quorum of authors' entries are in by then. When the
    present less the lag, on the grid, is at or below the parent's frame, the leader names the first grid frame above
    the parent instead, once that is at least the floor lag and the quorum lag behind its present (until then it waits
    within the view: a grid step plus the larger of the two lags from the parent's frame; with a quorum lag near the lag
    cap the view can time out first, as it did before the floor, no worse). The quorum lag is each other voter's lag, by the same rule from its own entries' lateness, and
    the (q - 1)-th smallest of them: with the leader's own entries, a quorum of authors. One author's stale stamps move
    the lag but not the quorum lag. The floor applies only where the fault model holds a faulty member (t >= 1, n >= 4).
    At n = 2 the quorum lag is the other member's lag anyway; at n = 3 (t = 0) it defends nothing, and with one lossy
    member it moved cuts for mixed results (longest stand-still 0.5/1.1/1.3 s against 1.2/2.1/0.8 s off [V],
    @engine-architect's condition). The backlog and progress caps apply after the floor, as before: a cap at or below the parent proposes
    nothing and spares the view.
    - Why: without the floor, a leader whose lag is higher than the previous leader's had no cut above that leader's
      block, and its view timed out. At n = 4, with a window of one, such views alternated with certified ones and the
      two-chain rule committed nothing. A member could do this at will by sending entries stamped 1.5 s back to two of
      the three others only, four times a second: up to 25 s without a final cut in a minute, 50 s in five [V, pe-agree
      hostile sim]. With the floor, the honest members stand still at most 1.5 s past the first 6 s
      (`stale_stamps_to_some_members_cannot_stall_finality`; 9.3-15.7 s with it off), for entries stamped 90 frames back
      on the node sim's default links (5-30 ms). That bound was the row's case, not the attack's in general [V, a
      back-stamp sweep over 20-120 frames, seeds 1, 3, 4 and 90, floor on or off]: at 60-75 frames back on the default
      links the backlog cap held the targets on the attacker's stale chain for 8-23.5 s past 6 s of a 30 s run, and at
      60-90 at about 100 ms on every link nothing went final in the run (seed 90 at 60 aside: 0.1 s). At 120 at about
      100 ms it was 6.8-7.6 s past 6 s; at 90-120 on the default links at most 1.5 s; within 45 frames back under 1 s. Four honest members at 100 ms, all active or one quiet, stand still at most 0.2 s [V],
      so it needs the attacker. The backlog cap's hold bucket (v0.1.4, below) bounds the attack to one burst, measured
      at node level for one hostile author attacking from the session's start: at 20-120 frames back, on the default
      and ~100 ms links, the honest members stand still at most 8.5 s (start-up included) and at most a second once
      the attacker's buckets have emptied (`stale_stamp_sweep_at_every_back_stamp_and_link`; 19.8-22.3 s without it). Over the 160-seed hostile fuzzer the worst stand-still fell from 8.9 to 2.0 s at
      n = 4 and from 3.2 to 1.8 s at n = 7, and no seed is under 6 s of frames at 8 s (5 of 120 and 3 of 40 before).
    - Why the quorum bound: without it, two members on lossy links took the floor (282 times over pe-app's two lossy
      rows), and their floored cuts left the other's late entries to later cuts: finality trailed further behind (pe-app's
      lossy rows: p95 3.0 -> 3.5 s at 10 % loss, 9.5 -> 14.2 s over 120 s [V]). With it, those rows are as before.
    - Cost [V, the rows' printouts]: once a low-lag leader has led, the working lag is the quorum's, not each leader's.
      Entries stamped between the parent and the floor that haven't arrived go into a later cut, so they are final
      late, and every replica re-runs from their stamp; since P2-1 none of them void. In 30 s, two slow links into
      two members (`slow_links_to_some_members_cannot_stall_finality`): 8, 9 and 14 of the slow author's entries final
      late with the floor, 8, 9 and 11 without, the same stand-stills; one member 250-300 ms slow to everyone
      (`a_member_slow_to_everyone_keeps_finality_moving`, 60 s): 0-1 with or without. Honest slow links into some members only didn't raise their lag in the node
      sim, because the slow author's entries reach them sooner by fetch, and a fetched entry is no lateness sample.
    - Left open: one author sending stale stamps to every member raises every leader's lag, and a quorum's, to the
      cap. That is no stall, but finality then trails the present by up to `cut_lag_cap_s` (1 s) while it lasts. A cut
      lag from a quorum of authors would close that; it is a design item after v0.1.3. With cuts no longer stalling,
      the parent moves on sooner, so a slow chain falls "far below the parent" (the backlog cap's short wait,
      section 3) sooner too, as that rule intends.
  - **The measured delay comes from the receivers** *(in force)* (@engine-architect's plan, option (a) of
    @item:primordial-engine/pe-app-stamps-a-slow-member-s-entries-ahead-by-i). The author can't see a one-way delay:
    its round trips halve an asymmetric one, and the clock offset folds the rest in. Each member keeps the lag's
    samples per chain as well (the last 128 of each other member's chain, with each entry's seq), signed: negative
    when an entry arrives before its stamp, so a lead that is too large shows and can shed (@engine-architect's Medium
    on 0238ca46; the lag counts an early entry as on time). Its votes and timeouts carry, not signed, one report per
    chain with at least 16 samples: (author, chain, the 95th percentile in frames, the seq of the entry at that
    percentile). That seq, not the window's newest, is what makes the correction exact (@design-reviewer's M1 on
    0238ca46): just after a lead rises, the slowest samples are the oldest, stamped with the old lead, and adding the
    new lead to them would ratchet it up. **A silent author's report is left out** (scale fix 5.3, the user's go of
    2026-11-29 via @coordinator-opus; @fable-reviewer's active-then-idle measurement): a chain whose highest final
    stamp (`final_high`) lies more than 1 s below the final frame [I] gets no report, until a newer entry of it is
    final. Before, every vote carried a report on each member that had ever sent 16 entries, until it left, so idle
    players still cost each vote about 50 B per player [I, a report's fields]. Both figures come from the final
    record, so every member drops and restores a chain's report at the same final cut. The samples stay, so the report
    is back with the author's first final entry. The author keeps each other member's report from its latest vote or
    timeout that carries one (so a silent author keeps the last it saw; by epoch and view, since views restart in each
    epoch) on its current chain, and S3's `own_lateness()` (S3 v1.8) returns them raw. The driver knows the lead it stamped each seq with and corrects each report by it; at n = 2 it
    takes the one report, and at n >= 4 a quorum-rank figure, not the largest, so one faulty member can't push the
    lead up alone. A report is a hint from an authenticated link: a wrong one moves only the author's own lead, which
    the driver clamps (a world setting of a few seconds). The samples leave out what the lag leaves out: fetched
    arrivals, a backlog a vote or timeout claimed first, and an outage's backlog: after silence from a peer
    longer than 0.3 s (a local setting, `outage_silence_s`; coordinator), its entries stamped below the frame of the first arrival after it (the outage
    mark) waited out the outage, however they come, since a transport that queues through a dark path flushes them
    before any fresh claim (@design-reviewer: unmarked, the first report after a 10 s blackout read 22 s
    and pe-app's lead jumped to its 3 s clamp; marked, the reports stay at 16-25 ms and the cut lag at 66-75 ms after
    a held-and-flushed 10 s blackout in pe-agree's sim [V]). A joiner's import is treated the same way
    (@item:primordial-engine/friend-test-11-27-the-host-s-0-5-s-input-lag-at-j). It samples nothing until its replica
    has stepped to E (the driver's stepped frame, F3 S2; a driver that never reports one counts as imported at the
    first tick). From then on every peer's entries stamped below the present at that tick count as the import's
    backlog: they queued behind the import's own traffic. [V, the friend test's 18:05Z joiner, kit c7cbc175] The
    inviter's entries reached the joiner about 1 s late during the import, and the joiner reported 1,042 ms. The
    inviter's stamp-ahead lead rose to 49 frames, so its own actions lagged 0.8 s for about 4 s.
    [V, pe-agree sim, `a_joiner_reports_no_lateness_from_entries_that_queued_behind_its_import`] With a 1 s slow link
    to the joiner for a 3 s import, the joiner's largest report over the next 3 s is within the fast link's 100 ms;
    without the rule it is the import's (at least 800 ms). These exclusions bias the report low, since the entries a vote
    overtakes are the slowest; the exclusion stays, because after a real outage they would inflate the lead (measured
    negligible at n = 2, below). The 16-sample minimum and the 128-sample window assume a member that streams hands,
    as every M1 member does: a chain of edits alone would wait 16 edits for its first report, and its window would
    span minutes. Measured [V, pe-agree sim, release, n = 2, B -> A slow, A -> B fast, 2 seeds each]: A reports B's
    95th percentile at 1,216-1,225 ms on a 1.2 s fixed link and 1,483-1,500 ms on a 0.9-1.5 s one, over a seq 150-300
    behind B's head; B reports A's at 2-3 frames. On the jittered link 3-15 % of B's arrivals at A are left out as a
    claimed backlog (a vote overtook them), and 0.1-0.2 % in all on the fixed one; the percentile still matches the
    link. A lead stepped up by 0.5 s reads, corrected, at most 1,216-1,225 ms on the fixed link and 1,500 ms on the
    jittered one (with the window's newest seq it read 1,716 ms). With a 1.2 s lead on the 1.2 s link, a drop to 0.3 s
    reads 316-325 ms from 1.1 s after the drop, once the entries already in flight on the slow path have arrived.
  - *Residual:* a faulty leader can name its present (or a frame just behind it) and void entries in flight. That is
    visible as voids per leader.
  - *Residual:* a member with no hand stream (an agent) can stamp up to the lag in the past and win same-frame races.
  - *Residual (the outage mark's threshold, 0.3 s; @engine-architect; coordinator):* *(in force)* 0.3 s is three cut intervals with nothing at all from the peer on any lane, which a single lost
    datagram doesn't cause, since the other lanes keep arriving. Measured at 1 s [V, pe-app, two machines on loopback,
    one run each]: a 0.3 s blackout left leads of 20 and 23 frames, a 0.7 s one 49 and 1, held for the 3 s window and
    then drained. Measured in pe-agree's sim [V, n = 2, 60 Hz, 30 s, 4 seeds, stalls held and flushed,
    `repeated_stalls_at_two_outage_thresholds`]: with 0.5 s stalls every 3 s, or 0.8 s every 2 s, of both uplinks or of
    one, 0.3 s against 1 s gives no late voids in either case, the same longest stand-still (0.5-0.9 s), the reports
    at 16 ms instead of 0.47-0.78 s, and a lower mean final lag (0.37 s against 0.58 s, 0.52 s against 1.1 s). A
    dropout of 0.3 s or less still sets no mark and is sampled at its age (0.28 s at most). Two costs remain [I]:
    - A step up in delay of more than 0.3 s (a link handover, say 0.1 s to 0.5 s) is read as an outage: the mark
      falls at the first arrival at the new delay, so about the next delay's worth of arrivals goes unsampled by both
      the reports and the cut lag, and neither reacts until about twice the new delay after the change. The author's
      entries can void as late meanwhile.
    - At n >= 4 the others finalize through one member's stall, so its entries in flight can void as late. With a
      1 s mark the lag would learn from a repeated short stall and protect the next one; with 0.3 s each repeat can
      cost voids. At n = 2 nothing is certified while either side is dark, so the stall's entries wait (measured
      above).
  - *Residual:* lateness is measured over all authors, so a member that back-stamps its entries raises every
    leader's lag, up to the cap. It costs finality latency, never safety.
- **The last cut needs a child.** When cuts pause (idle, or the session ends), one empty cut follows, so the last
  content becomes final before it is saved (model v0.1: "every content cut ends final"; ctl-skipempty, a proposer
  with nothing new proposes nothing, fails it).
- **A proposal** carries its parent's quorum certificate, and after a timed-out view a timeout certificate. The
  entries it covers travel by name; a voter fetches what it lacks (section 4).
- **Voting.** A member votes at most once per view, never after timing out in it, and only for a proposal of its
  current view whose cut it has checked: every newly covered entry is held, linked in chain order back to the parent's
  head, signed by its author for this line, and stamped below the frame (model: validity: chains;
  AcceptProposalUnchecked, NoSignatureCheck). The vote is one hash over (cut, the voter's own root), carried in the
  voter's next ack, with the voter's chain heads beyond the cut (section 4) and its self-test verdict.
- **The lock.** A proposal that does not extend the previous view's certificate must carry a timeout certificate, and
  a member votes for it only if its parent is at least as high as the highest certificate in that timeout
  certificate (model: NoLockRule gives a split-brain without it).
- **Certificates.** q votes for the same (cut, root) are a certificate. Votes for one cut with different roots that
  can no longer reach q for any root raise `RootSplit` (model: VoteWithoutRoot).
- **A root split ends the view at once** (L4', coordinator). A member that sees `RootSplit` on its
  current view's block times out at once instead of waiting for the timer (a timeout is always safe). That timeout is
  no fault and doesn't grow the adaptive timeout, so each step of the repair ladder costs about a link delay.
- **The split cut is re-proposed unchanged** (L4', coordinator, @fable-reviewer). While the block on
  a parent that split is uncertified, every leader proposing on that parent proposes the split block's cut again: the
  same frame and heads (`Core::split_cut_on`), the latest view's if several split. A repair's revote is for the split
  cut (pe-diverge revotes the reference's root at it), so a re-proposal at a newer frame would leave it nothing to land
  on, and each newer cut would be a new split episode that restarts the ladder (measured: 15 split cuts at one height
  over 3.5 s at n = 2 before; one with the pin). No voter rule changes: a cut's frame is bounded only from above (at
  most the voter's present plus the tolerance), so an older frame is still acceptable. Once the height is certified,
  the next height's cut is built on the grid as usual.
  - **The newest root is cast again in each pinned view** (coordinator, @diverge-eng's trial). A driver votes each cut once (pe-replica's `Driver::drive`), and a revote after a repair, in a view
    this member already voted in, is answered `AlreadyVotedThisView` and counts only from the next view. So pe-agree
    keeps this member's newest root and verdict for each cut it was asked to vote on (from every `vote` call, a revote
    answered `AlreadyVotedThisView` included), above the final height. When the current view's proposal re-proposes
    a split cut it holds a root for, it casts that root at once (`Node::recasts` counts them). Without this, with the
    pin alone, nobody votes in the pinned views and the split is never certified [V: pe-app's split tests]. A re-cast
    never sends a self-test report: the verdict's report went out with its own `vote` call, so a long repair doesn't
    walk into the 16-report bound per member.
  - Tests (pe-agree): n = 2 with one member's root wrong for 3.5 s, and n = 4 with two (no root reaches q = 3): every
    split at the height names one cut, that cut becomes final at every member, and the line goes on. At n = 2 with
    the root wrong for about 30 views, voting as the driver does (each cut once, the verdict, the repair's revote):
    more than 16 re-casts per member, one split cut, final, and at most 2 reports sent per member (its own and one
    relay). pe-app: the two fault tests and `a_fault_over_a_slow_link_heals_in_one_episode` (every message 50 ms late)
    each end in one episode with finality.
- **Timeouts.** A member gives up on a view after a timeout and sends a timeout carrying its highest certificate; q
  timeouts are a timeout certificate and move everyone to the next view. The timeout adapts: derived from the
  measured round trip, and growing after consecutive timeouts. A timed-out view is never recorded as a fault. At
  n = 2 the slow member leads every other view and finality needs two consecutive good views, so a timeout below its
  round trip would stop finality for ever.
  - **The adaptive timeout is required at n = 2** (model v0.1, measured). At q = 2 one premature timeout spoils its
    view, and P of them alternating with good views hold finality off for 2P + 1 views: with P = 3 the model is live
    in 8 views and not in 7 (bound-n2-early), and with timeouts that may always fire early (a timeout that never
    grows past the round trip) it never finalizes (ctl-early). So pe-agree's timeout grows after each timeout, and
    shrinks only as cuts become final, never merely because a view succeeded.
  - **An asymmetric link** (@item:primordial-engine/finality-stall-past-the-lag-cap-with-no-lead-n-2, rulings). With B -> A slow and A -> B fast, B gets A's proposals and votes at
    once, so it forms each certificate first and enters the next view at once, while A, who needs B's vote over the
    slow link, proposes a slow trip later. B's own views look short, so a timeout derived only from views that
    succeeded expires before A can propose; when a certificate also reset the growth, views alternated certified and
    timed out and nothing became final (measured [V], pe-agree sim, n = 2, 60 Hz, 1.2 s one way: 4 of 12 seeds
    stood still 23.9 s). Two rules fix it. The growth halves at each commit instead of resetting at each certificate
    (@fable-reviewer: halving, so a steady slow link doesn't drop back to a too-short timeout after each
    final). And the timeout covers twice the measured wait for a view's proposal (below). With both, the same 12
    seeds stand still at most 8.4 s, mean lag at most 6.14 s.
  - **The known limit past stamp-ahead's clamp** (ruling). Without a lead, a member whose entries take
    longer than the lag cap abstains in every view whose cut omits them (section 3's outage rule), twice per final by
    its progress bound, and each abstention costs a slow round trip. Measured [V], same sim, with the fix, 2 seeds
    per cell, both directions, 60 and 120 Hz: a 0.3-0.6 s one-way delay stands still at most 0.3-0.7 s; 2 s at most
    18.0 s (mean lag 6.2-11.5 s); 3 s at most 22.1 s (mean lag 10.2-15.1 s). Main before the fix stood still 9-25 s
    at 2 s. Stamp-ahead keeps links up to its clamp (about 4 s) out of this regime.
  - **The limit on links of several seconds** (v0.1.4; the user's named case, many players of varying connection
    quality all stamping seconds behind; @fable-reviewer and @engine-architect, coordinator). Confirmations start
    after three to five round trips (about five on links of 3 s or more) and then trail the present by about three
    round trips; at 6 s one-way none started within 60 s. Until M2, which removes views and their timeouts. Measured
    [V, pe-agree node sim, release, the product's `Timing::default()`, n = 2, both members on symmetric one-way
    links, seeds 1-3, 60 s]: the first cut is final at 6, 16, 31 and 46 s for 1, 2, 3 and 5 s one-way, then one cut
    per round trip (2, 4, 6 and 10 s); at 60 s the final frame trails the present by 5.1-5.2, 10.0-14.0, 19.8-19.9
    and 29.2-29.3 s (2.5-3.5 round trips); at 6 s one-way nothing is final in 60 s, and each member ran 6 views, so
    every view ended at the 10 s timeout ceiling. [I] Past about 5 s one-way they never start: a view needs a round
    trip, and the round trip (12 s) is longer than the ceiling. At n = 4 and 8 on mixed 0.2-3 s links the first final comes
    at 5-14 s and the final frame trails the present by 6-11 s. The start-up's cause: each view's timeout starts at
    about 1 s and climbs by backoff (at n = 2 the other member's timeout ends a view at once, and such a view doesn't
    grow it). A rule that let it climb faster while cold (quick views counting toward the backoff, and the proposal
    of the view just left sampled) gained nothing at 3 s one-way (31.2 s either way; 45.3 to 35.2 s at 3.5 s) and
    isn't built; a seed from a measured round trip would need a seam call that M2 deletes within weeks.
- **Finality: two-chain.** A cut is final when its child, proposed in the very next view, is certified. On good links
  that is about two cut intervals.
- **Verdicts at the cut** (S3 v1.1, coordinator; S3 v1.20). Only an included entry can be void. A final cut's
  newly included entries take effect at their stamps, in chain order, except `BackStamped` (section 2) and the
  membership rules (section 8). Stamps alone decide: no verdict comes from how late an entry was included (`Late`,
  stamped below the previous final cut's frame, is gone). Every honest member names the same deciding cut for each
  verdict (harness P4). A fork of an included entry is the fork fault, not a second pending entry.
- **An outage's entries are delayed, never void as late** (coordinator, from @design-reviewer and @fable-reviewer; @shader-lang's blackout test). After an outage the
  leader names its present less the lag, over a parent from before the outage. It holds little of the others'
  backlog yet, and a vote checks only what a cut includes, so without these rules the backlog stamped below that
  frame is late at the next cut: in pe-agree's sim, a 10 s blackout at n = 2 voided 102-118 edits and 61-314 hand
  entries per run (crates/pe-agree/src/node_tests.rs, `no_entry_made_during_a_ten_second_outage_is_voided_as_late`).
  - **The voter abstains.** A member doesn't vote for a cut that omits one of its own entries stamped at or above
    the parent's frame and below the cut's (one below the parent's frame is late on its own). It times out in that
    view at once, without growing the timeout (as for a root split); the timeout carries its chain heads (section
    4), and it pushes the omitted entries, at most 256. Two bounds keep it from stalling the line:
    - *by progress* (coordinator, @fable-reviewer's concern): at most 2 abstentions between two final
      cuts. With only a per-entry bound, a sustained one-way delay above the lag (B to A, 0.9-1.5 s at n = 2) makes
      every cut A leads omit a fresh B entry, B abstains in each, and nothing became final in 30 s (measured; the
      model's ctl-early profile). With it, and B also making an edit every 10 frames
      (`a_slow_link_above_the_lag_cap_still_finalizes`): on links above the lag cap (1.2 s fixed, 0.9-1.5 s) the
      final frame stands still at most 3.8-6.1 s, and 24-113 of B's entries per 30 s are void as late, 2-5 of its
      397 edits among them; on a link below the cap (0.5-0.9 s) it stands still at most 0.9 s and nothing is void.
      Entries from an author whose link is slower than the lag cap are the slow member's residual above: pe-app's
      stamping ahead (not built yet) keeps them, and until then an edit among them is re-sent by rule 3 below;
    - *per entry* (@design-reviewer's L1): at most 2 views for one own entry, monotone: once an entry's are used up,
      it never abstains for that entry or any below it, however leaders alternate their omissions.
  - **A view that can't be certified ends at once.** A member that holds more than n - q timeouts for its current
    view times out in it too, without growing the timeout: a member never votes after timing out, so no
    certificate is possible. At n = 2 that is the other member's one timeout, so an abstention costs a round trip,
    not the leader's timer.
  - **The leader caps its cut.** A cut's frame is at most the lowest last-held stamp among other members' chains
    known beyond what the leader has linked: claimed by a vote's or timeout's heads, or seen checked beyond a hole.
    The capped frame is rounded down to the grid, and a frame not above the parent's proposes nothing yet; if that
    view then times out, its timeout doesn't grow the leader's next one ("no cut possible" isn't a failed leader).
    The view isn't given up at once, since the backlog may arrive within it (measured: giving it up at once tripled
    the longest stand-still on a 1.2 s one-way link); and if the leader proposes in it after all, its timeout grows
    as usual (@design-reviewer's L1 on b4b8bedb). The leader waits for each chain once, and not again until the chain
    reaches what was claimed (scale fix 5.1's rule (b), @coordinator-opus with @design-reviewer): for its backlog when
    the wait begins (at most the author's pending cap) at the author's rate, plus 1 s; past that while the chain
    still advances here (it moved in the last 1 s), up to a bound, from the wait's start, of the pending cap's worth
    at the author's rate plus 1 s (about 41 s with the forty-second cap) [V,
    `a_chain_that_keeps_advancing_is_held_past_its_sized_wait_up_to_the_bound`; its control, the mutant
    `CapWaitUnbounded`, holds past the bound]. A chain that stops advancing is waited for no longer than before, so a
    member that claims entries and never sends them holds cuts back once (measured: 5.5 s at 120 Hz when written; 1.7
    s on 6f9b37a2, with the four- or the forty-second cap), and a drip-feeding author no longer than the bound
    already allowed. Why: without the relay (scale fix 5.1, section 4), a backlog after a blackout of everyone drains
    by fetch, more slowly than the author's rate, and the sized wait ran out under it [V, pe-agree sim, release,
    `outage_run_with(4, 10 s, 30 s)`, seeds 81-100, seeds with Late voids, summed over members]:

    | build | relay off | relay on |
    |---|---|---|
    | before 5.1's (b) | 4 of 20: 82: 380, 89: 256, 92: 204, 93: 136 | 1 of 20: 88: 60 |
    | (c), the author's own Progress heads as fetch hints | 7 of 20, 4-432 each | 1 of 20: 88: 144 |
    | (c) and (b) | 0 of 20 | 0 of 20 |
    | (b) | 0 of 20 | 0 of 20 |

    Seed 88 with the relay on was a defect of the sized wait already (main before 5.1); (b) fixes it. (c) alone made
    it worse, unexplained, so it isn't built (coordinator). "Once" is per chain and claimant (@design-reviewer's L3): when a claim's asks
    run out unanswered it is dropped with its wait, and another member's claim on the chain starts a fresh one; a
    claimant whose claim went unanswered is ignored on that chain until the chain reaches it, so a chain is waited for
    at most f + 1 times. Past the wait the cap no longer holds for that chain, even for entries waiting in the
    leader's own queue: those then void as late (the known limit in section 2). R3' (coordinator) tried
    holding the cap at the first queued stamp past the wait; it deadlocked finality once a slow member returned
    (@engine-architect): each leader's cap fell below a block the core had already certified, so no
    proposal could extend it, and a capped leader spares its view rather than failing it. Reverted (coordinator; `finality_recovers_when_a_slow_member_returns_and_both_sides_defer`). Only members' claims count (a
    removed member's don't, once membership changes, section 8). Entries on a chain claimed beyond them are left out
    of the adaptive lag, as fetched ones are.
  - **Far below the parent, the cap waits at most 1 s** (v0.1.3; @shader-lang's diagnosis, after @fable-reviewer's
    (b'), coordinator). A chain whose held stamp is more than the lag cap (`cut_lag_cap_s`, 1 s) below the frame of the
    leader's parent (the block its highest certificate names) is waited for at most `CAP_WAIT_EXTRA_NS` (1 s) from when
    it was first seen there, across waits, and not at all past that. The time is forgotten once the chain is within the
    lag cap of the parent or no longer claimed ahead of what is held. The halving memory counts the wait as it does
    anywhere else, once the wait itself stops holding: far below the parent only shortens how long the cap holds. A
    return that keeps draining keeps its wait while it advances, so it isn't counted; a chain that advanced once and
    stopped is counted about a second after its last advance (@neon-reviewer: a first form exempted any chain that had
    advanced since it was first seen far below, so an author could open such chains one after another, each holding
    the leaders about 1 s, never halved; `a_wait_that_advances_once_far_below_and_stops_counts_a_halving`,
    `fresh_chains_stopped_far_below_run_out_of_waits`, `a_wait_that_drains_far_below_then_stops_short_counts_a_halving`).
    Why: the parent already passed what the chain lacks up to it, so a long wait to link that only stalls. Since admission keeps a dark
    author's whole backlog (section 2, v0.1.3 part 2), a member back from 60 s dark at n = 3 brought about 14,400
    entries; every leader's cap sat at its last-held stamp (about 3 s) under a parent at about 63 s, so nobody proposed
    until the wait's bound lapsed, and members 0 and 2 stood still about 30 s [V, pe-agree sim, release,
    `a_quorum_keeps_finalizing_when_a_member_returns_from_a_long_dark`: 16.9 s within 62-80 s before, and its control
    `CapHeldBelowParent` the same; 1.5 s after, with no fault, refusal or equivocation]. Within the lag cap the wait is
    as before: entries in flight, a slow or holed link, and a blackout of everyone, whose backlog lies above the parent
    (a first form that shortened every wait at or below the parent let 892 of one seed's outage entries be passed at
    n = 4 with the abstention mutated off, `at_four_members_the_cap_alone_holds_an_outages_backlog`). A chain idle for
    over a second and then claimed ahead counts as far below too; its claim is a few entries, whose sized wait is
    about 1 s anyway. **Where the line costs** (@fable-reviewer): a link steadily slower than the lag cap now gets the
    no-wait behaviour after its first second far below, so the leader proposes past that author's in-flight entries
    (the author abstains, section 3's outage rule, and they are re-run when a later cut takes them) where it used to
    wait out its views [I, reasoned: @fable-reviewer's slow-link measurement, n = 3, 1 -> 0 at +0.5 s and +1.5 s,
    seeds 301-304, came out identical to main on stand-still, lag, abstentions and passed entries, so it shows no
    regression there but doesn't measure this cost]. The rule is leader-local: no wire format, hashed setting or consensus number changes, so builds
    with and without it mix. The returning member's own catch-up is the replica's (the cliff fix), not this rule's.
  - **The hold bucket and its lockout** (v0.1.4; @fable-reviewer's direction, the coordinator's calls, seconded by
    @engine-architect). (**M2 F6: removed.** No cut has a leader's cap or a parent any more, so nothing drains a bucket.
    The F6 cleanup removed the bucket, the lockout, `cap_hold_s`, `cap_hold_refill`, `AgreeStats::cap_empties` and
    `AgreeStats::cap_locked`. Two rows named below now carry what they still check:
    `after_an_empty_a_refilled_bucket_holds_nothing_at_the_parent` is
    `the_back_20_and_30_attackers_stand_the_honest_members_still_once_at_most`, and
    `a_persistent_attacker_gets_one_episode_per_lockout` is
    `a_persistent_back_20_attacker_never_stands_the_honest_members_still`. The rest of this item is the v0.1.4 record.)
    Every bound above judges how a chain looks, and its author steers that: a wait that fills
    starts afresh, a drip every 250 ms counts as draining, and a chain that the next delivery lifts back within the lag
    cap of the parent forgets its time far below. So an author stamping entries back and sending them only to some
    members held those members' caps at the parent for as long as it kept sending, and with two targets at n = 4 the
    views they led stayed empty: 8-23.5 s past 6 s of a 30 s run at 60-75 frames back on the default links, nothing
    final at 60-90 frames at about 100 ms (seed 90 at 60 aside), and 6.8-7.6 s at 120 frames at about 100 ms [V,
    @shader-lang's sweep; a trace showed one hold lasting 0.2-13.4 s]. The bucket
    budgets the harm instead.
    - *The bucket.* Per author, this member keeps a bucket of `cap_hold_s` (3 s, local), starting full. On every tick,
      whether this member leads or not (the parent counts across views), it drains by the time any of the author's
      chains alone stops a proposal: claimed ahead of what is held, still waited for, and its held stamp on the grid at
      or below the parent. A tick drains at most 250 ms (@fable-reviewer: time this member wasn't looking, a hitch or a
      laptop resuming, isn't time an author held it). It is defensive: in the node sim a held chain's wait itself
      ends across a 5 s hitch, so the hitch empties nothing with or without the clamp [V, a trace;
      `a_5_s_hitch_empties_no_hold_bucket` is a guard). It refills at `cap_hold_refill` (0.5 s a second, local), on draining ticks too. Once it is
      empty, the author's claims hold the cap no more, in that same tick. A `cap_hold_s` of 0 means no author's claims
      hold the cap at all, above the parent too.
    - *Time to empty.* An author holding at the parent on a share f of the ticks empties its bucket after
      `cap_hold_s` / (f - `cap_hold_refill`) of holding: 6 s only at f = 1, 7.6-8.5 s measured at back 60 on ~100 ms
      links (seeds 1-4). Below f = 0.5 it never empties. Over the longest stand-still of every stalled cell of the sweep
      without the bucket, f is 0.934-1.000 [V], so the refill keeps its margin there.
    - *The lockout.* For `halving_keep_s` (300 s, local) after an empty, the author's claims hold nothing at or below
      the parent, even once the bucket has refilled; its claims above the parent still hold, and they stop no
      proposal and drain nothing. Without it the bucket alone made three cells worse than no bucket [V]: at 20 and 30
      frames back the attacker's chain holds at the parent only now and then, so cuts trail without a stall, but those
      holds drain its bucket; once a target's bucket refilled after its empty, its claim held the cut below a parent
      that had passed the stale stamp meanwhile, and the honest members stood still 1.6-6 s at a time where with no
      bucket nothing stood still (`after_an_empty_a_refilled_bucket_holds_nothing_at_the_parent` and its control
      `NoLockout`). Resuming only once a chain is claimed ahead above the parent again was rejected: the author steers
      that condition (the coordinator).
    - *Kept and counted.* Buckets are kept by author across epochs, joins and leaves; a non-member's goes once it is
      full and its lockout has run out. `AgreeStats::cap_empties` (S3 v1.29) is a running total of empties and
      `AgreeStats::cap_locked` the authors locked out now, for the admin indicators (`Node::cap_empties` per author
      while its bucket is kept); neither removes anybody. A count that keeps rising points at a member stamping stale
      entries, or at one whose link is seconds behind. Past an empty, cuts pass the author's held stamp, so its
      entries come late and every replica re-runs from their stamp (none void, section 2). Leader-local: no wire
      format, hashed setting or consensus number changes, so builds with and without it mix.
    - Measured [V, pe-agree node sim, release], one hostile author attacking from the session's start: at 20-120
      frames back on the default and ~100 ms links (the sweep, `stale_stamp_sweep_at_every_back_stamp_and_link`, four
      seeds) the honest members stand still for at most one burst, 8.5 s at the longest (start-up included), and at
      most a second in all once every target's bucket has emptied (each does once, and never again). The rows bound
      it at 10 s. `NoHoldBucket` (the control): 22.3 s.
    - Guards, not tests of the refill: attackers that pause 6 s in every 13, whose stamps advance at a half or a tenth
      of real time, and two hostile authors at n = 7, at once or taking turns. Without the bucket they stand nobody
      still past the start, apart from one n = 7 shape (four of the five honest members targeted, 120 frames back on
      ~100 ms links, seed 4: 15.9 s without the bucket, one burst with it).
    - *The end of a lockout.* After `halving_keep_s` the author's claims hold at or below the parent again with a full
      bucket, so an attacker that persists gets one episode per `halving_keep_s` (300 s), not one in all: two or three
      stand-stills of 1.2-2.1 s each while the resumed hold flaps and the bucket drains to its next empty, 3-5 s in all
      [I, scaled from a run with `halving_keep_s` at 10 s: 4 empties per target in 60 s, and nothing stood still while
      both targets were locked out; `a_persistent_attacker_gets_one_episode_per_lockout`]. At 20-30 frames
      back, where no bucket stood nobody still, that is the price (the coordinator accepted the trade). An admin sees it in `cap_locked` and the
      empties count, and a kick ends it.
    - The design bound [I, untested]: an author that regains holds but stops short of an empty (each hold under the
      time to empty, each rest as long) could stand a leader still up to half the time, and no empty is counted. No
      attacker in the node sim regains a hold once cuts flow; whether one can is the coordinator's next diagnosis (an
      attack starting at 20 s, then one latching on after a blackout of everyone).
    - Size [V, `no_honest_row_empties_a_hold_bucket`, every row at 3 s and at 2 s]: no honest row empties a 3 s
      bucket. The rows are blackouts of everyone (10 s at n = 2, 3 and 4, 60 s at n = 2 and 4, seeds 1-10), 10 % loss
      with 5 % duplicates and 200 ms reorder at n = 2, 3 and 4, slow links into some members, one member 60 s dark,
      repeated 10 s dark, the slow-link rows, and the user's named worst case: many players of varying connection
      quality, all pushing stamps up to several seconds behind (n = 4 and 8 on mixed links of 0.2-3 s, seeds 1-3;
      lowest level 2.70 s; those rows stand still 5.9-14.3 s at either size, with no empty, from the links alone). The
      lowest level any bucket reached is 0.51 s, in the 60 s blackout at n = 4 (seed 2). A 2 s bucket empties in that
      row and costs 816 entries final late, with the same stand-still, with or without the lockout (over the 20 s the
      row runs after the empty; what a locked honest author pays over the rest of `halving_keep_s`, at a second
      blackout for instance, isn't measured). So the size is
      3 s (the coordinator: 2 s only if it costs the honest rows nothing). pe-app's honest rows (dark, outage intake,
      lossy links, a slow member, the outage mark) assert no empties.
    - Scope: node level. Past an empty the replicas re-run the author's late entries, for up to `halving_keep_s` under
      the lockout, which in pe-app can hold a member's votes (B3), so finality under this attacker with replicas waits
      on pe-app's row (@ticket:primordial-engine/pe-app-row-finality-under-the-targeted-stale-sta).
  - **Claims count only as far as they are plausible** (the coordinator's ruling, options 1 and 3 with the halving
    memory, after @fable-reviewer). At n = 7 one hostile member stopped finality for about 40 s with one validly signed
    entry: seq 82,324 (then u64::MAX) on its own chain, seen beyond a hole while the others held seq 9. The leader
    then waited the whole pending cap for that "backlog", and later the same member's votes claimed inflated heads on
    honest chains, about 38 s more each [V, pe-agree sim, a diagnosis run at n = 7, seed 2]. Four rules bound it:
    - *Bounded by the author's budget* (option 1). A claim counts at most the held head plus the author's rate budget
      over the stamps in between, plus the burst (saturating: a u64::MAX claim counts no more than any other). A
      claim seen beyond a hole runs to that entry's own signed stamp, clamped at the leader's present plus the lag cap
      as they stood when that entry was first seen, so a far-future stamp buys nothing, now or later: an unfilled
      claim can't grow with time (@chunks-reviewer; otherwise, once an implausible flag lapsed, it would be worth the
      whole pending cap). An honest member stamping ahead by more than the lag cap (stamp-ahead allows up to 3 s,
      the cap is 1 s) has its claim fixed short of its head by up to about a second of entries; its next arriving
      entry raises the claim and clamps it at the newer horizon, so this shows only if it stops sending right after
      the entry beyond the hole (@chunks-reviewer). A claim from votes runs to the present plus the lag cap: the margin for an
      honest voter that held the entry before it reached the leader.
    - *Corroborated* (option 3). A vote's claim on a chain counts only from the chain's author, or as the (t + 1)th
      highest of the voters' claims, so at least one honest voter vouches for it. A claim seen checked is the author's
      own signature, so it needs no corroboration.
    - *The halving memory.* When a wait for an author ends with the gap unfilled (its time runs out, or the claim's
      asks run out), that author's next wait is halved for each such chain, until 6, when it waits no more. Such a
      chain reaching its claim later undoes its own halving. A wait filled in time on another chain undoes nothing:
      this is the reading of the ruling's "a gap filled in time restores it" that keeps its bound. An author's live
      chain starts and fills a short wait at nearly every cut, since votes name its heads before they arrive, so under
      the literal reading any author with a live chain is always waited for in full [I, by reading; V: the first
      form of `unanswered_waits_halve_and_a_filled_one_restores`, with the literal reading, counted no halving]. A wait whose chain reaches the
      claim it waited for, even one grown since, ends, and a fresh wait starts for the rest. A halving also lapses
      `halving_keep_s` (300 s, local) after its wait ran out (@fable-reviewer): a chain that can never reach its claim,
      an honest member's from before a restart, would otherwise keep it for good, and a member that restarted a few
      times in a long session would never be waited for. So the total one author holds cuts back by unanswered claims
      is about twice its first wait per `halving_keep_s`, at most twice the pending cap at its rate. Bounded claims
      keep the first wait short for an author whose chain is current (its backlog counts only to the budget over the
      stamps since its held head). The halving count is per author, applied to all its chains: an honest member that
      restarted, whose old chain can never fill, has its new chain's waits halved until the old halving lapses. That is
      the trade-off `halving_keep_s` tunes (@chunks-reviewer).
    - *Implausible chains.* *(in force)* Two entries of one chain whose seq gap exceeds the budget for their stamp gap (a gap below
      0 counts as 0) are implausible. The rule reads signed data only, so every member that holds the pair reaches the
      same verdict, given the same budget inputs (consensus-hashed, so session constants) and the same world rate.
      It is checked once per entry, when it is first stored, against the nearest held entries of its chain below and
      above it, and against the chain's anchor: the lowest entry of the chain this member checked among those stamped
      since it last saw the world rate change. The anchor catches a chain with no hole that runs faster than the
      budget, whose neighbour pairs all fit: a member meters such a flood into a growing backlog of plausible claims,
      and without it the leader's waits would hold cuts at the flood's linked head, which falls behind real time (found
      by the flood test at n = 4, 2 x the budget: final frame 528 after 10 s, where 960 was wanted). It starts again at
      a rate change, because a signer charges its bucket at the rate it had: an honest chain signed at the full budget
      at 60 Hz would drift over the 90 Hz allowance after about 37 s (@chunks-reviewer). Entries stamped ahead across
      the change (at most the stamp-ahead allowance, 3 s) drift well within the spare burst. A flood split over
      several chains of one key, each within the budget, has no implausible pair, so this rule never flags it
      (@chunks-reviewer's question). What bounds it instead [I, by reading; measured only at two chains, where the
      flood test reaches its 8 s floor]: the receipt budget is per author, not per chain, so all of a key's chains
      share one author's tokens, and what they send past it waits in that author's pending cap and `defer_bytes`; and
      the halving count is per author across its chains, so unanswered claims on more chains hold cuts back at most
      about twice the first wait per `halving_keep_s`, as above. pe-agree doesn't yet limit a key to the one extra
      chain `Rechain` allows (section 8). It removes nobody (the user's rulings: admins remove): it is counted
      (`Node::implausible`, `AgreeStats::implausible`, S3 v1.18, for the admin indicators' "implausible reports"), and
      the leader waits for that author's claims no more, from that moment until `halving_keep_s` after its latest
      implausible pair (@chunks-reviewer). The flag lapses because the verdict also depends on the judge's world
      rate, so a member misjudged at a rate change isn't left without waits for good. A hostile author is flagged
      again by its next implausible pair, and the count stays. "Ignored" and "fault" stay apart (@fable-reviewer's
      trap 5): the leader's wait is a local choice and may use its present; the fault uses only the two signed
      entries.
    - *The bound errs loose* (trap 7). The budget is the rate times the stamp interval plus twice the burst.
      `submit` keeps an honest member within the rate times the interval plus the burst once: a token bucket on its own
      stamps, filled to the burst and refilled at the rate per frame of stamp, refusing past it with `OverRate`
      (S3 v1.18; retryable a frame or so on; pe-api answers `not_ready`). So an agent's burst of edits in one frame,
      or edits re-sent after an outage, are refused and retried, never signed into an implausible chain (trap 3).
      The doubled burst also covers a pair signed at one `SimRate` and judged at another, up to about twice the rate.
    - *Requirement on stamping ahead* *(in force)* (trap 4; pe-app's lead, `stamp.rs`, and its unbuilt successor): the lead
      shrinks no faster than the budget's slack, so the entries of frames whose stamps the clamp holds still fit the
      bucket. Faster, `submit` refuses hand entries with `OverRate` (counted as refused, never a fault).
  - **Which side does the work** (measured, sim): at n = 2 (seeds 61-64) the cap alone voids nothing and the voter
    side alone leaves 0-2 edits void per run; at n = 4 (seeds 81-83), where three votes make a quorum without the
    owner, the voter side alone leaves 1-8 edits void when all four come back from a 10 s outage, and the cap alone
    voids nothing. Both together void nothing in either. The mutants `NoAbstention` and
    `NoBacklogCap` turn each side off. Since the outage mark keeps the cut lag low after the return, the voter side
    alone voids at n = 4 on fewer seeds: 4-8 entries on seeds 86, 94 and 99 of 81-100, and none on the others [V,
    main dd765d0a]. F3 S2's `Progress` and K8's outage allowance moved those races: `NoBacklogCap` now voids on 6 of
    81-100 (82, 84, 86, 87, 91, 98), 4-232 entries each, and the control runs on seeds 84, 86 and 87 (28-232) [V, S2
    merged with main e4df3b28]. The sim is deterministic per seed since pe-agree's maps became BTreeMaps (@design-reviewer); sim figures measured before that carried run-to-run noise from HashMap order, so their ranges
    hold but don't reproduce exactly by seed.
  - *Residual:* an edit can still be void as late, for example when a member at n >= 4 is cut off while the others
    finalize past its stamps. Edits get a re-send backstop in pe-api (rule 3 of the ruling, placed by @api-eng and
    @engine-architect): the voided edit and the same author's later edits refused because of it are re-sent in
    order, with preconditions checked, backing off up to the one-minute bound, with one notice of the outcome. Hand
    entries are never re-sent.

- **Cuts follow what a quorum has stepped** (F3 S2, diverge-eng/slow-member-design.md S2). A member whose replica
  steps behind the present can root, and so vote, a cut only once it has stepped to the cut's frame. At n = 2 a leader
  naming cuts near the present then got no votes from a member stepping 8 s or more behind, and finality stopped (the
  M1 recording, 2026-11-20).
  - **`Progress`.** *(in force)* Once a cadence, each member sends every other member of its epoch `Wire::Progress`: its stepped
    frame and its linked chain heads beyond its final cut. It is unsigned; the link authenticates the sender, and a
    member that misreports can only slow cuts it could already stall by not voting. The stepped frame comes from the
    driver through S3's `Agreement::stepped(frame)` each tick (pe-app's Sim passes its replica's next frame); a driver
    that never calls it counts as keeping up, so the present stands in. A stepped frame never moves back.
  - **The leader's progress cap.** A cut's frame is at most the q-th highest stepped frame among the members, this
    one's included, once q have reported. That is the q-th member, not the slowest, so a healthy quorum never waits on
    its slowest member. The cap joins the backlog cap: the lower of the two applies, rounded down to the grid, and a
    view it keeps empty is spared like the backlog cap's.
  - **The frame only.** The design also capped the heads at what the q-th member reports holding. Built as a frame
    bound (below the stamp of each chain's first entry fewer than q hold), it stalled a slow link: B's `Progress`
    reaches A a one-way delay late, so A's cuts fell below the B-led parent and A's views timed out (9.1 s stand-still
    on B -> A +1.2 s, against the 8 s bound [V]). A voter that lacks an entry a cut names fetches it as before, and a
    solicited fetch is exempt from the pending cap.
  - **The backlog's acks** also come from `Progress`: a member's head on this member's chain counts as a vote's
    heads do (section 2, pacing at the author).
  - Tests (node_tests.rs): `at_n_2_finality_follows_a_member_stepping_behind` and
    `at_n_4_one_member_stepping_behind_leaves_the_others_final_lag_unchanged`. The no-lag controls, and the no-lead
    stand-still's pending-cap control, run with the mutant `NoProgressCap`: the stepped frame reaches the leader a link
    delay late, which is itself a lag.
  - **What a report can do** [V, node_tests.rs]. Reports never move back, and a report above this member's present
    plus the frame tolerance is clamped there (within the tolerance's clock skew no member can have stepped further,
    and a cut beyond it isn't votable here), and one received before this member has a present is dropped (Progress
    repeats), so a wild value can't stay. One member reporting low can't hold cuts back: the cap is the q-th highest, so
    that would take a blocking set, which could stall by not voting anyway (`a_false_low_report_from_one_member_of_four_holds_no_cut_back`).
    A member reporting high only lifts the cap back to where it was before S2: at n = 2 a member 8 s behind that
    reports itself current stalls finality as it did then (`a_false_high_report_is_clamped_and_costs_only_what_the_cap_saved`).
    - *After a rollback, an import or a resync* the driver's replica may be below what it reported, until it re-steps.
      That costs latency, not correctness: rooting a cut re-steps to it (`root_at_cut`, gone in F6's cut retirement,
      2026-12-17), and the cap waits for no report to come down (@engine-architect, @diverge-eng's point 3).
    - Through a slow stretch (a member stepping 40 of 60 frames a second for 20 s, to 400 frames behind, then catching
      up), the final frame stays within 30 frames of its stepped frame and never stands still more than 100 ms; with
      `NoProgressCap` it stood still 24 s. Hitches (1 s every 3 s) pull the final lag to 72 frames at most
      (`finality_trails_a_member_through_a_slow_stretch_and_catches_up_after`, `hitches_cost_finality_about_their_length_and_no_more`).
      On machines, R3' on main 6f9b37a2 agrees (@engine-architect).
    - *With nobody slow it costs nothing* [V, sim, 60 Hz, seeds 61-62, `progress_cap_healthy_cost`]: the mean final
      lag is 19.7 frames at n = 2 and 19.8 at n = 4 with the cap and with `NoProgressCap` alike; on a B -> A +1.2 s link,
      224.9 frames (max 300) with the cap against 234.0 (max 522) without.
  - The consensus hash is v9: no new setting, but a new message.
- **A second vote in a view is a self-test report** (coordinator; S3 v1.3 shape by
  @engine-architect). A member votes once per view. The driver's `vote` after a repair returns
  `AlreadyVotedThisView` when this member's latest vote went to that cut and the cut isn't final, even if that vote's
  view has ended (a split ends it at once, and a certificate moves it on). The repaired root counts from the next
  view's proposal of the cut, which the driver votes for normally; the lock and finality are unchanged.
- **Only signed verdicts count** (S3 v1.3, @design-reviewer's Medium on it; pe-agree crates/pe-agree/src/core.rs).
  - Whenever the driver hands `vote` a verdict that names a split, pe-agree sends it as a signed **self-test report**
    (line, the split cut, the verdict) on the Protocol lane, whatever becomes of the vote. A verdict in a vote is
    unsigned, so it is only a hint and is never shown.
  - A member relays each report the first time it records it. So two different verdicts from one member reach every
    honest member, even when the member sent each to a different peer.
  - A member's first verdict for a split is final. A second, different one is equivocation: a `Fault`, and that
    member shows `Failed` from then on. `Failed` therefore wins whatever order the verdicts arrive in, and every
    member shows the same verdicts. pe-agree refuses to send a different second verdict of its own.
  - A report never changes a vote: roots are counted from votes only. A report from a member that did not vote for
    the split cut is never shown, since `RootSplit` lists voters only.
  - Every newly recorded verdict re-emits `RootSplit { cut, roots }` for each split block of that cut, with each
    voter's verdict for the split (`NotRun` if none). The newest `RootSplit` for a cut supersedes the earlier ones.
  - A verdict names the split it was run for (`SelfTest::Passed { split }`), and a report whose verdict names
    another cut is refused, so a verdict from an earlier episode never counts for this one.
  - Reports are kept for split cuts from the committed height to 64 heights above it, with at most 16 split cuts per
    member, which bounds what a faulty member can make others store.
- **The pick waits for finality** (L4'). During a split nothing new becomes final: the split block B gets no
  certificate, and its parent is final only through a certified child in the next view, which is B. The newest final
  block is fixed by the certificates B's proposal carries, the same at every member that processed it. Members
  differ only in whether they hold that cut's entries yet (`EntrySource::final_cut` lags `CutFinal` while fetching),
  so pe-diverge picks its reference only once `final_cut()` names the cut of the newest `CutFinal` it has seen.
  (`final_cut` went in F6's cut retirement, 2026-12-17; the split and its pick went with the vote in F6.)
- **The order within a frame** (D37, coordinator, choice (a)): *(in force)* stamp, then the tie rank
  `H(line id, frame, author key)`, then author, chain and seq. *Residual:* keys are chosen before joining and the
  origin line's id is public, so a member can grind a key: about N frames of advantage against one chosen victim
  costs about 2^N keys, and the rank is predictable anyway. Not seeded from admission (choice (b) not built).
- **Settings** (with @engine-architect): *(in force)* pe-agree owns its settings record's format and version (the
  cadence, the cut interval, the lag's floor, cap and margin, the frame tolerance, the timeouts' floor and ceiling,
  the rate budget's fields, the retention caps); `NodeConfig::consensus_hash` covers the ones every member must
  share (v3: the cadence and timeouts, the frame tolerance, the rate budget's fields, `defer_bytes` and the cut
  interval);
  the bytes live in the world, hashed into the root. A change is an agreed entry and takes effect from the first cut
  that includes it, so every member switches at the same cut.

## 3b. Statements about parts of a world (regions, step 3d)

**Off unless `NodeConfig::state_every` is set** (pe-app sets it, unless a test turns regions off with `PE_REGIONS=0`;
everybody in a domain needs the same). Where everybody holds the whole world, frame signatures over its root
(divergence.md 3) say all there is to say.

With regions nobody holds the whole world, so there is no root to compare, and having all actions isn't enough to know
that a frame won't change any more: something may be on its way from a place I don't have. So each member signs a
**statement** (`pe_seams::Stated`, `Wire::Statement`, kind 25) about its part, every `state_every` frames, rounded to the cut
grid.

**What it says of one frame**

| | |
|---|---|
| its number | one more with every statement, whatever frame it is for; it goes on after a restart (`boot << 32`, as signatures' revisions) |
| up to where all is settled for it | when it signed this; nobody is ever taken to end below that |
| from where on what it stated can be put right | 0 as a rule; what it stated of earlier frames before saying so may be wrong, and it can't state them anew |
| the actions | the set digest of the state there, as long as everybody gets every action; zeros once they don't (step 5) |
| what is common | a hash over what lies in no cell and follows from the actions alone |
| for each other member who counts there | four hashes of 16 bytes: what both have, all I told them, all they told me, all actions that both were to have; and from which frame on what was told counts |
| the places I lack | cells, or cubes with all in them; at most 512. Whoever lacks more names the smallest by the cubes around them, until they fit: too much is left out of the comparison for a while, and settling goes on where somebody else has all of the larger one |
| the things I only guess | at most 128; one flag if there is more of either |
| the things I vouch for | what somebody else said they only guess, and I have for real |

- **What both have** is one hash over a list (`pe_seams::statement::shared`): the cells both have whole, each with its hash; the
  things both compute outside those cells, each with its hash; and the places and things left out because one of the two lacks or
  guesses them. Lists and chains, never sums: whoever chooses the contents could make two sums equal.
- **A running hash of what happened** goes with each thing, in its leaf and so in its cell's hash: over every action that named
  it, with whether it counted (pe-world's table by object, only in a world in parts). Two parts that differed once and are
  equal again still differ in that.
- **A cell with a guess in it** is a place the member lacks: its hash would be wrong. So the things named as a guess are those in
  no place that is named already, for example what it computes in another's cells.
- **So is a place that somebody has just come into after somebody else** (`Part::came_second`): the other one has it as it is by now, and they only as it was before, until they are told about two seconds later.
  Stated as if it were right it would differ at that frame for good, and with 6 below nothing would settle past it for ten seconds; two who run side by side come into the next place before that. It is named only
  - while the other one is in it in that very state and is heard, and came first, by what both have signed: else nobody might have it whole, and everybody would wait;
  - for ten seconds after coming in. What is still old then is stated as it is, so a difference shows and is put right, and the log says so;
  - cell by cell, only cells that hold something here, and only if all of them fit in with the rest: never by larger cubes, and never by saying that more is lacking.
- **What it has only as a copy outside those cells** it leaves out of what both compute without a word. Once that has come for real the frame is stated anew, though its state is the same (`Passed::left_out`).
- **The actions both were to have** (`pe-replica/src/replica/acted.rs`) are those that name a cell which both had when their frame
  began (present there or linked to it), and those that name none. It is a chain over the frames for each pair, so whoever comes
  into a cell later needs nothing from before, and gets that cell with all that happened in it. An action that leaves out a
  cell in which it acts isn't in it: what the two hold there differs then. One that names a cell too many costs only its bytes.
  **What a return came to goes into it too** (divergence.md 4.5k): at the frame at which it goes in, the disputed places that were worked out and from which
  anything reached a place that both had then. As long as only one of the two has worked them out, the hashes differ, and it is as if an
  action were missing: nothing is compared from there on, and nothing repaired.
- **Told and got** run since the two were both in the session (`chained`). A frame at which nothing is told leaves them as
  they are, so rest costs nothing.
- **After a time apart** (3c) what the two told each other meanwhile reached neither. It counts anew from the frame at which each heard the other again,
  and both name the later one: whoever reads a later frame of the other's than its own takes that (`Tells::named_since`). Until both name the same, two
  statements aren't compared at all (`Wait::BeginsAnew`), and nobody counts as lacking something. From that frame on all that is told is kept until the
  two worlds are put together, since it is stepped, and told, again. The actions' hash counts from that frame too, since a later return may bring in
  something from before it. So whether all that the other did apart is in shows by nothing that is counted, and it is stated: as long as something
  of it is held back, a mark of the signer's own stands in place of the hash (`With::not_in_yet`). Until it is gone the two don't count the same
  actions, neither asks the other for places, and neither begins to count anew because of it. A frame with the mark that somebody who has left
  stated last holds nobody up: it isn't stated anew.
- **Stating a frame is a promise** to stamp nothing below it, as an announcement is.
- **When others lack or guess something else there now,** the frame is stated again (`Statements::outdated`), so both leave out
  the same. So is one whose state has changed; until then it isn't stated (`withdraw`), but for what is settled (3c).
- **Whoever is far behind can't state some frames any more,** since their machine no longer keeps where things were then. They leave those
  out and state the later ones. If they had stated one of them, and it has to be stated otherwise now, for example because it leaves out
  a place that somebody else got since, the others are left with a wrong word. So from then on each statement says from which frame on they
  can put right what they stated (`Stated::from`), and an older one of theirs counts for nothing (`Statements::is_final`), or it would
  hold up everybody for as long as it is kept. **Never for a frame that was only forgotten:** every machine forgets after a moment, and if
  that counted, two who really differ would soon pass over it. What that gives up: if two really differed at
  such a frame and nothing of it is left later, nobody hears of it; and what somebody who has left told them alone isn't compared.
- **Nor does the word of whoever was gone right after a return hold anybody up:** if their part ended by the first frame stated since the world was put together with
  others' (3c), what they stated up to there counts for nothing where it doesn't fit. They can't put it right, and whoever stays has no state from before that they could. What is really wrong there shows between those who stay.
- **Nor does anybody state a settled frame anew,** except for whoever is back (3c). Somebody who comes in later may get a place there that they
  lacked as the others settled it, and state it with that. Then the others' word leaves out what theirs has in it, for good. So a word counts for
  nothing either once its author has said that the frame is settled for them. Two who have both settled nothing there still hold each other
  up, and whatever really differs shows in later frames as well. Only statements of the same game count for this, by the start counter in
  their numbers. What it gives up: if somebody settles a later frame before another's word on an earlier one has reached them, they never take
  that word; and if the two really differed there, and nothing of it is left by the later frame, now neither of them hears of it.

**A frame is settled for a member** (`Statements::settle`) when, for everybody who counts there:
1. all actions stamped below it are here (h), and each has stated it;
2. every two statements fit: the same actions, the same common things, the same of what both have, and told = got both ways;
3. nobody lacks a place that nobody else has whole, or guesses a thing that nobody vouches for, wherever that is, but for what only somebody silent could say more about;
4. the member's own statement is still what it holds;
5. each reckons with exactly those who count there, and nobody else; and
6. no stated frame before it is known to differ: two who miss nothing have there what isn't the same, and neither has stated it
   otherwise since, nor did the time of one of them end before it. What a member stated of a frame before it said that it won't put it right any more (`Stated::from`, `Stated::settled`) isn't looked at here.
   Nor is it once everything has fitted at five stated frames in a row since (`FITS_AGAIN`, about 10 s). Whoever took the other's version has it from a later frame
   on, and nobody states the frames before that anew: without this nothing would ever settle again though all have the same. What it gives up: if the
   difference left something behind that no two of them have in common, it's found only when somebody comes there, and put right then. After a rewind to
   that time two may begin with different versions, and compare them again (@chunks-reviewer).

Why that proves it: each frame follows from the one before and the actions, and what comes from elsewhere was told. So
only one world fits all the statements (shown by a small model, with a failing version for
each part).

- **Who counts at a frame:** its members there by the fold, silent or not, but for those whose time ended before it; and whoever
  is no member any more and has no end yet. Once they have one, the last frame that all have stated with them has to fit
  before anything after it does (`Statements::passes`). **Only as far as it is about them:** what they and each of the others
  stated there (`fits_with`). What those who are still there lacked or guessed at it, or had different among themselves, doesn't count:
  the later frame has to fit in all of that by itself, and nobody states the old one anew for what comes later. Without this nothing ever settled
  again once somebody new had come and left while another one waited for a place (case 44, `l44-750a`).
  That they had other things there than one of the others holds up only until everything has fitted at `FITS_AGAIN` stated frames in a row since, as between two who are still there, and so it is for
  somebody who was away and counts again. They may have left before they could state that frame anew, and nobody else can (case 4, `l4-793a`). Other actions, and what they told and somebody never got,
  hold up for good: no later frame shows those. [not run yet: `what_somebody_who_is_gone_had_otherwise_holds_nobody_up_for_good`]
- **Whoever can't tell by themselves that only somebody silent could say more** goes by somebody who is there (`missing`): a place far away that only a guess exists of never comes, so their own world doesn't
  say whom it waits for. If somebody who is heard guesses the same and has settled that frame, it holds nobody else up either. "The same" is the thing, or the place it lies in, or the missing place: if they lack only
  a part of that, they have to have the rest whole. **It is never a circle** (@chunks-reviewer): whoever settles a frame first has nobody's word for it, only the word they signed last counts, and what somebody had settled
  and took back (`reopen`) they settle again only by what they know themselves, since the others may have settled it by theirs.
- **Of what nobody has for certain** one member's version counts: the one that was last known to be right latest, and after three rounds one drawn among all who guess it (`Statements::newest_copies`,
  `Statements::is_ours_to_say`). **The body of a player who is alone where they are goes by that player's own version instead** (`OwnBody::Of`), with their hands and what hangs on them, as long as they guess
  it too. The reason isn't that it is theirs, but that where it goes follows from their own actions alone, and only they surely have all of those. So it holds only between guesses: whoever has it for certain
  comes first. And it ends as soon as somebody else is present in the cell that this player signed to be in: then two may have to do with each other, and all of it is drawn as one. No player gets a say over a
  shared action by it. Nobody else's guess goes in at that player either, or they would pass it on as their own. Without the rule whoever a player had walked away from could win the draw with the place where
  they had last seen them, and that place's guess never ended.
- **What only somebody silent could say more about** holds nobody up (`Ranges::waits_for_silent`, @chunks-reviewer): a guess, an old copy or a place of which everybody who could know better is silent, or
  has stated that they don't know it either. It stays a guess, and the statement names it, so whoever still hears that one says how it is. It ends once they are back or their end is known. Nobody silent is ever
  taken out by themselves (the user), so without this whoever was going over to somebody whose line dropped settled nothing any more, for good (803, `whoever_is_left_alone_by_a_dropped_line_settles_on`).
- **It is said of stated frames only,** and one that fits settles all before it: what a statement names runs since the
  beginning. What differed between two stated frames and is equal again shows in a cell's running hash if anything
  happened in it.
- **Otherwise it waits,** however long, and `waits` says for what. If all that is left is that two differ in what both have
  (`apart`), one of them computes wrongly.
- **What members tell each other of things that come near** (world-model.md 3.5b) goes through the node (`node/telling.rs`), off
  without statements, since they are what shows that nothing told got lost:
  - `Wire::Told` (kind 28): the teller, whom it is for, and for each frame and group the hash of its state, whether it is a guess,
    and perhaps the state itself (at most 1.5 MiB; a larger one is only named). Or that something told before isn't so. With
    `anew` it is all they tell from that frame on, in place of what they told before. About 64 KB a message. If that takes several, each says
    which part it is (`Part`), and they count together once all are there: messages may overtake each other, and what a missing part names would
    be taken back and put in again, for which all since then is stepped twice (case 44, `l44-753c`: without end). What was told by itself meanwhile stays.
  - `Wire::FetchStates` (kind 30) asks for states by their hashes, at most 64, and `Wire::States` (kind 29) is the answer.
  - **Unsigned:** it is taken from its teller, or from whom the receiver asked to pass on what is theirs (`RelayFor`). A teller who
    can't reach somebody sends it to everybody, and whoever passes their messages on hands it over. What was told is in both
    signed statements, so whoever changed it on the way would only hold the frame up.
  - **Each sender has a budget:** 32 MB at once and 4 MB a second. What is past it is dropped, and told again as something lost.
- **What the simulation does for it** (`pe-replica/src/drive.rs`): each signature frame's record keeps what a statement takes
  (`pe_seams::Part`: hashes, ranges, what is missing, none of the rows), from where its root was taken. Once the floor passes
  the frame it is stated. When a re-run, a late entry or an import changes the world there, it is withdrawn with all above
  it, and stated again when it is held. In a world in parts no frame signature is sent; switched back to whole ones, a world's
  roots are signed as ever. `ReplicaConfig::state_every` is how often, there alone.
- **Every pair is compared,** also of two others. Leaving out those who can't have reached a place is step 4.

**Taking and sending.** A statement counts whoever brings it, if its signer signed it and counts there. Each sender has a
budget (512 at once, 50 a second), charged before the signature is checked. Kept are the last 300 stated frames, then every
tenth, and none that is settled. Two different ones under one number are proof against their signer: both go to
everybody, and nothing else follows from them yet. A member that hears somebody only through another gets their
statements that way too, as it does their announcements.
The statements kept of one member name at most 16,384 places in all. For a newer one that names more, the oldest that name any go, and the
log says so: the newest can still settle all before it, and one that lacks something never proves that two differ. This member's own statements
of those frames stay as they were made.

**Proof only of what is still held.** Two different statements under one number show only while the first is kept: once a corrected
one has taken its place, its number is forgotten. And that somebody **vouches** for a thing is their word alone; so is that
they miss something. Both are left for step 4.

**Somebody is gone** (a quit, a crash, a kick, a split, a new game). Their time ends in the places they had alone, and their
right to act ends with their last action that anybody present has; this is about the first.
1. The world notes who was taken out, when, and who was a member then: they have to speak, as long as they stay
   (world-model.md 3.5b). Nobody who came later has to.
2. pe-agree passes on what it holds of theirs. Half a second later the driver hands out what this member has to say of them
   (`Node::gone_to_say`, `Parted`, `Input::Gone`), and again whenever a later statement or action of theirs turns up:
   - the last frame at which its own statement fits with theirs, and theirs with those of others who are gone. Theirs doesn't
     fit where it reckons with somebody whose time had ended before, or where they missed or guessed what nobody else has;
   - how far it has settled itself;
   - their last statement and their last action that it has; and whose ends it reckons with. An end is named by whose it is and
     the frame at which it began, and whoever reckons with one reckons with the same member's older ones too.
3. **An end holds once all name the same last statement and action** (`World::ends`). It is the lowest fit, never below what
   anybody has settled, and otherwise no later than the end of another whom one of them didn't reckon with (`Ends::of_all`): what was
   stated past that was computed with the other's part, and nobody can correct it. What was settled was settled with their statements and
   past no end that wasn't known, so no single word throws anybody back behind it.
   **Whoever left in order was there until then,** however long nothing has settled: if all who speak name their own `Leave` as the last action, by its entry and not by its frame, the end is the frame
   of the `Leave` (`Ending::is_in_order`, `Left::by`). All have everything they did and have stepped with it, so nothing is stepped again because of it, and what they did stays. What they had
   computed otherwise or told somebody nobody can put right, wherever the end is; it holds settling up until five frames have fitted (`Statements::passes`). For whoever is thrown out, crashes or drops out, it stays as above. Nor for whoever lets go of their part because they are too slow: they haven't stepped the time up to that word. **Whoever gives up**, as the others wait for them alone, had it until that word of theirs if
   everybody names it as their last action (`l46-1123d`); what else they did in that frame doesn't count for that. They are still here, so nothing
   else ends their time, and all step again from there on, some seconds. The others wait up to three seconds for that word and all before it. Whoever has all of it says so at once, also while their own world is being worked out again (`l46-1157d`). Another's end can still lower it. [I: the tests are written, not run yet]
   Until then nothing settles from the frame at which somebody was taken out, also if they are a member again by then (`Ends::open_from`): what
   their old game computed last would never be compared with anything else.
4. It becomes known later than the frame it is about. The replica steps again from there on, a re-run's copy as well: time stops
   with the step from that frame's state on (`World::end_presence`), which is itself as they all stated it. What the one who's gone
   told of later frames is taken back, since nobody can compare it. The world forgets an end after a while; the replica keeps it for the
   frames it is about, unless the entry that took them out turns out never to have been.
5. **Whoever goes on later** doesn't count in the frames between (`Gap`), and an older gap stays when there's a newer one.

## 3c. What somebody did apart (regions, step 4)

**Only where members send each other what concerns them (`parts_only`) and go on without whoever is silent.** Elsewhere everything goes in
as it comes, as ever.

Two sides that didn't hear each other have two histories, and in a world in parts neither has what it takes to put them together entry by entry:
the states of the other's places are missing. So what the other side did goes in all at once, when it is worked out how the two go
together. Until then this member's world has to stay what its own side made (`node/holding.rs`, `pe_seams::holding`).

- **It begins at the silence,** not when they are back: once nothing has come from somebody for 3 s, by whomever. From then on what gets here of
  theirs is linked, asked for and passed on as ever, and **has no effect**: it isn't served, and no kick or admission among it changes who is a
  member. What had an effect before stays, so does what goes in between two times apart.
- **When they are heard again,** what they stamp from this member's present on goes in at once. That frame is where this member's own history
  ends: after it, it is a mixture. An announcement that is itself older than 3 s doesn't count as hearing them.
- **From when somebody is heard again until something has settled with their return in it, only 15 s without a word count as away, for everybody** (`Node::is_away`; @chunks-reviewer, @engine-architect). What
  settles, what is stepped again and what is held back go by the same time. While a return is worked out, a slow machine stands still for some seconds: by the usual 3 s one return became six, each over a
  longer history (case 45, 892). That also goes for one who never was away here and only takes in what the others joined: each of its pauses had the others step again all that hadn't settled, for two
  minutes (case 46, `l46-1001b`). Whoever is away already gets no longer time by it.
- **What somebody on this side has in their world goes in here too.** One of two may have got the last actions of somebody who then fell silent, and
  the other only later. Their statements differ in the actions, each asks which ones the other has (4.0), and what is named and held
  back here takes effect at its frame like any late entry. All that is named, or nothing if any of it lies more than 10 s back [I]: that is a
  return, and is worked out beside the game. Nothing either if any of it is of an old game that needs an admin's word (divergence.md 4.5k).
- **`take_in`** lets the rest in: all of those named, who are heard again; of anybody else the places of a chain that another's history had in it.
  Several who come back go in one after the other, and until the last is in, this world stays a mixture from where the first of the rest was heard
  again. If the world was put in as of a frame, only what comes from there on is told as a change.
  Of whoever sent this member nothing while they were apart all is in as soon as they are heard again. If something of that time comes later all the same, it is held back and this world is a mixture as before (`Holding::end`).
  Without that end this member planned the return only up to the last full ten seconds, and the rest took a second one (803) [test: `what_is_held_back_later_says_as_well_where_this_world_ends`; not run yet].
- **They count as silent for settling until a statement of theirs fits this member's,** at a frame from where all is in, with the same actions
  behind both. The others settle without them meanwhile and are ahead of what they state, so while somebody is waited for so, the last 16 stated
  frames are kept though they are settled. **This member's own statement of one stays as it was said** whatever is worked out again: one alone
  on their side settles a frame in the very tick in which they state it, and the other's comes later. If something was told of it since, it is
  stated anew under a new number, as long as the running hashes haven't gone past it (`Passed::from`). Only those who wait for this member take
  that: for everybody else the frame is settled and stays so. To take back what is settled it has to be opened again first (`reopen`),
  and then all of it is taken back at once: two old statements would settle it again.
- **Nobody waits for somebody who still loads the domain** (`Agreement::loads_at`). They are a member from the frame that lets them in, but have no world until all of it is here, over a slow line after minutes. Until they are in,
  and have worked out what was done since the domain was given, they promise with their clock to stamp nothing earlier (`next`; the driver keeps to it with its stamp floor), and to state nothing up to that frame
  (`Counts::states`, the one after it, signed). Once they are in that frame stays, and `next` goes on.
  - **Below it nobody waits for their statement, compares it, or counts them where it is drawn whose version of a guess stays.** From it on they count like anybody. That goes by the frame they named, not by whether their first
    statement is here: two who had heard different things could each have ended the same guess with their own version (@chunks-reviewer) [test:
    `whoever_has_not_heard_a_newcomer_yet_ends_no_guess_that_the_newcomer_ends`]. Whoever doesn't know the frame yet waits for them, which costs time and nothing else. It never goes back.
  - **They themselves settle nothing below it.**
  - If they leave, or fall silent, together with somebody else, that one's part goes on up to where their statements fit, over the frames that the one who loaded never stated [test: `whoever_leaves_together_with_one_who_loads_keeps_what_they_did`].
  - The first two settle on, never more than 3 s behind, while a domain takes 45 s or 64 s; before that they stood still for as long. What was built meanwhile is there for all three, and all settle in the end [V, games
    `whoever_still_loads_holds_nobody_up`, `whoever_loads_on_a_slow_line_has_all_that_was_done_meanwhile`].
  - It says nothing of who is in and then never settles anything: for that they have a minute (divergence.md).
- **Somebody whose game had ended and who is let in anew** counts like any newcomer from there on. What turns up of their old game stays held back
  until it is named: an admin may have to agree first (`HeldBack::needs_a_word`). For that the first and the last frame of which anything of that
  game was ever held back stay known here, also once some of it is in.
  **Whoever goes since their return never got in** says so with their `Leave` (`pe_seams::is_out`; divergence.md 4.5s). Once that is linked, their game counts as ended from the frame after it (`Node::those_who_go_out`), and a word
  is always needed. The `Leave` itself counts at once, also where they weren't heard. That frame stays the game's name when they are let in anew, so a word given before that counts.
- **What a world holds** (`Holds`) goes with everything it gives to the other side: up to which frame it is its side's alone, the last entry of each
  chain in it, and what of it is held back, with the stamp of the first of each run. Said is what is **worked in**, never what is merely here.
  **Of a chain of which nothing ever came here** it names the head that this member's own start named, for any frame from that start on (`Node::started_with`). That is a chain
  that had ended by then, like that of a game somebody restarted since. Whoever gets a start without it takes its first action for missing, calls for a start from before that,
  and gets none (case 4: a newcomer stood still for good, with a start from somebody who had been cut off). Asked where such a head lies (`HoldsBack::last_place`), it says that it is right there, though nothing of the chain is here: with no answer nobody
  who began with a start could plan a return (case 4, `l4-742b`).
- **Memory begins behind what is held back:** that stays, while what came after it goes to the disk. Asked for the last place of a chain below a
  frame, the log never names one behind an entry that it still has and that is stamped later (`HoldsBack::last_place`).
- **The horizon** of somebody apart ends at the first entry held back, and so does what is known of them (`Silent::acts`).
- **Who counts as gone for good** is asked by what is in effect: `Parted::act` names nobody's held entries, so all present name the same.
- **Whose rights:** what an admin whom the other side made does here after hearing each other again has no effect until all is in. Nor
  is somebody a member here whom the other side let in.

Shown by: `node_tests/holding.rs` [I: not run yet].

## 4. Dissemination

### 4.0 Where an entry acts (regions, D2)

With regions an action is to go only to those who need it (world-model.md 3.5b). Then nobody has a whole chain, and the numbers in it
no longer show whether something is missing. So in a domain of which everybody has a part, **an entry names each cell it acts in, and
its author's previous entry there** (`Entry::places`, `pe_seams::acting`).

- **It goes to whoever needs one of the things it is about at the start of its frame or right after it.** So it reaches somebody who
  comes in at that very frame, whom nobody tells of a thing that stands still.
- **The cells** are those of the things it is about, as its author sees them when they sign it. Each goes as its number around
  the author (`Centres::number`), by their last presence before it in the chain: the nearer, the smaller, so the cell somebody is
  in takes one byte and those up to three around two. It doesn't depend on how far their range goes. The previous entry goes as
  how many back it is, 0 for none.
- **It names none** if everybody gets it anyway: presence, governance, scripts, a push (its author's pushes of the last second are one
  sum, which decides about the next one wherever it is), what something elsewhere hangs below, what is about
  a thing without a place or one its author doesn't have, and what a chain has before its first presence.
- **The format** of such an entry is 2: format 1 with the list after the payload, `how many u8 (1 to 64)`, then for each, by rising
  number, two LEB128 numbers: how far its number is above the one before, and how many entries back. Each in its shortest form
  alone, or an entry would have two ids. An entry without the list has format 1, bit for bit as ever.
- **It is as its author saw it.** They may be wrong about where a thing is, as long as they lack somebody else's action on it. Once that
  is there, their replica steps the frame again, asks again who needs the entry, and it goes to whoever is new. Only somebody
  who is gone in just that moment can't: "what somebody left behind", below.
- **Two signed entries that don't follow each other** in a cell prove that their author named one wrong.
- **Until actions are held back** everybody still gets all of them, and checks every list once nothing can come before it any more
  (`pe_replica::follows`). Any mistake is one of ours: `FollowCounts::wrong` has to stay 0.

**An entry its author took to be no business of somebody's, though it acts where they are,** shows in none of their numbers. They
find it in one of two ways (`pe_replica::lacks`):

- **A later entry in the same cell names it.** It is asked for by chain and number (`Wire::FetchRange`), from its author first, then
  from the others who have the cell. If it lies before one had that cell, it is in what came with the cell: it is put aside.
- **Nothing names it, but the statements of two don't fit for a second** (`Stating::unlike`). Each then asks the other which entries act
  where both were, from the last frame that fits on (`Wire::FetchActs`, at most 2,400 frames). Nobody has to name the cells, since
  everybody knows who had which. The answer (`Wire::Acts`) names entries by chain and number, those that name no cell among them; what
  is new is asked for as above. If the actions fit and only what became of them doesn't, those beside such a cell count too: the
  author may have named the wrong one. If the two fit again at the newest frame, but not at the first that isn't settled, it is
  asked about that one: a push counts for a second only.
  - **What an answer doesn't reach is asked for on from there,** a tenth of a second later, until all is read (`Asked::read`); the next
    round begins at the start again. An answer holds at most 2,400 frames and 4,096 entries, some 8 s of three players. While settling stands, the last frame that fits
    is soon minutes back: asked from there each time, what was missing later was never found, and settling stood for good.
- **Whatever places an entry names, the answer has it if it concerned whoever asks** when whoever answers stepped it
  (`Tells::needed_by`; @chunks-reviewer). Nobody can tell from an entry that the places in it are wrong, and one that names a far cell
  and is sent to one of two alone would show in none of what they compare. Of a cell that somebody got before they were there,
  the answer has what acted in it by the replier's own step. Kept as far back as an answer reaches.
- **No repair between two before that is through** (`Lacks::still_asks`; divergence.md 4.5h): until the other has answered up to the
  frame asked about and what they named is here, or they were asked in vain three times. The 5 s that two have to be apart count
  from then on. Whoever names entries there never were delays only what is between them and the one who asks, by a minute.
- **What was done in a cell between the frame at which somebody got it and the one in which they come there** was sent only to
  those who were there. That frame itself is asked about too, for the sake of an author who was gone before they learned of it. So whoever gets a cell asks its giver at once which entries act in it in those frames, by naming the cell. The
  answer says up to which frame it is complete, which is as far as its giver has everything themselves. The rest is asked
  for again until that frame is reached, of the giver and the others who have the cell in turn.
- **It is asked again** ever more rarely, from twice a second to every 16 s for an entry and from every 2 s to every 64 s for the
  question, until the entry is here or all is settled without it. After three rounds, and at least eight times (a minute), nobody
  has the entry, and it is let go of until somebody names it again: while nothing settles it would be asked for for ever.
  **What came and waits for its author's rate budget isn't asked for again** (`Carries::waiting`). It was, ten times a second, and
  whoever gives it had nothing left to send of what others had done there: whoever came to two players saw the second stand still for
  5 s, and 7 s late after that (`1343p4`).
- **What is asked for on coming to a place is let in as fast as it comes** (`Carries::let_in_soon`), as an outage's backlog is: it takes
  the author's outage allowance, no token. At the ordinary rate an author who acts 180 times a second is caught up with by only 75 a
  second. The allowance grows by as many as were asked for, and never past what the author may have made in those frames, so nobody can
  flood anybody with it. What is asked for since statements don't fit, or of whoever has left, goes by the ordinary budget.
  - Its price: what is stamped before the arrival goes unsampled for lateness, about a second of samples each time. So the lag adapts
    more slowly for somebody who keeps going from place to place.
  - **If some of it came,** whoever gave it is asked for the rest a tenth of a second later, and it counts as asked for the first
    time. An answer holds what its giver may send at once (`Node::may_serve`: 127 entries at 60 Hz, 0.7 s of a player's hands). Asked
    for ever more rarely all the same, eight answers took a minute, and what wasn't here by then was let go of and had to be
    named again. Each of them sent the world back to its first frame, so after a reunion nothing settled for minutes.
- **One answer names at most 4,096 entries,** counted one by one however few runs they make; one that names more is refused. Each
  costs its sender as much as a thing they tell of, since each is looked up.
- **What one member's answers name** is at most 16,384 entries at a time, a quarter of what is asked for at all, so nobody fills the
  list with entries there never were.
- **When it comes,** all from its frame on is read again, as it is stepped again.

**What somebody left behind** (@engine-architect). They move or take a thing where they take it to be, it lies elsewhere already, and they are gone
before they learn it. Whoever is where they took it to be has the entry and not the thing (`Outcome::NotHere`); whoever has the thing doesn't
know of the entry. If the two have a cell in common, their statements don't fit and the above finds it. If not, nothing does. So:

- **As soon as nobody has heard from somebody for 1.5 s** (`Stating::quiet`; they count as gone after 3 s, so it's there before anybody
  settles without them), **or they left or were removed** in the last 10 s, each member looks through that member's entries from 10 s
  before what is settled on. Those about something that isn't here it names to the others (`Wire::Acts` with the number `LEFT`): by
  chain and number, some bytes in all, the newest 1,024.
- **It is said again** after half a second, one, two and so on up to every 16 s: somebody may have had no link just then, or still have
  heard from the author.
- **Whoever lacks one asks for it,** of whoever named it. It costs nothing while nobody falls silent, and then as much as there are such
  entries. Who has the thing nobody needs to know.
- **Nobody asked for such a message, and it may be made up.** So it counts only for an author from whom the receiver hears nothing
  either, and at most 1,024 entries that one member names are open at a time.
- **One that comes after its frame was settled** is taken in all the same, for whatever is worked out again later, and counted
  (`LackCounts::left_late`) and logged.

**How somebody knows that they have all they were sent** (`node/numbers.rs`; only in such a domain). The numbers in a chain don't
say it any more, and the previous entry in a place shows a gap only once the next one comes there.

- **Each author numbers its entries for each receiver by itself,** 1, 2, 3 …, over all its chains, in the order they go
  (`Wire::Numbered`). The number stands beside the entry. One that goes to somebody late has their next number then.
- **With each announcement it signs how many went to each so far** (`Wire::Counts`), and the same `next`. Whoever has all of them
  has every entry stamped below that frame that was sent to them (`Node::whole_from`). An entry its author never took to concern
  them isn't missed that way: the statements show that (3b).
  **`next` goes no further than it is known to whom everything goes.** An action that names a place is sent once its frame is stepped, some frames after it was stamped.
  So as long as one of those waits, the count names its frame (`Node::said_whom_below`), or it would say that all is there while the last frames are still to be
  sent. Nothing showed it as long as two heard each other: what came late took effect at its frame. But two sides were put together without the last frames of the other one,
  each time.
- **What is missing is asked for by number** (`Wire::FetchNumbers`) after 150 ms, then ever more rarely, up to every 5 s. An entry no longer
  in its author's memory is named by chain and place in the answer, and fetched as any range.
- **They are between two games:** each by the frame it came in at, as its announcements say (`Heads::back`). With a new game of
  either they begin at 1, with all that the author stamped since both came in.
- **Over a dead link** whoever passes the author's messages on also passes on the numbers, the counts and the asks.

**Whom an action goes to** (only with `NodeConfig::parts_only`, which pe-app sets unless a test asks
for less with `PE_REGIONS=0` or `1`; without it everybody gets all of them):

- **A chain's first entry, and one that names no place,** go to everybody at once.
- **One that names where it acts** goes at once to whoever has one of those cells, as its author sees it when they sign it (pe-app's
  `Chain::submit`).
- **The replica decides at the end of each step** of its frame (`pe_replica::replica::sending`): whoever needs one of the things it is about,
  its author's body, or something it made. Who is new goes through the driver to agreement (`Tells::to_send`, `Carries::send_act`),
  which sends it to them under their next number. Asked again with each roll-back, it goes to whoever is new then, and nobody is
  taken back.
- **When the other has a new game,** what they are sent anew is what was sent to them, not all there is.
- **It is counted, whether it is on or not** (`SendCounts`): to how many each action went and would have gone, and how many would
  have heard of it only with a roll-back (`late`). Whether the choice was right can't show there, since whoever is found to need an
  action is sent it. It shows at whoever lacked one: with it on, `LackCounts::unlike` has to stay 0 among honest players, or each
  one be explained (@chunks-reviewer).
- **When the players' places in a machine's own list are given anew,** or a re-run's copy gave them otherwise than the live line, what
  was decided before counts for everybody.
- **A statement then says nothing of all actions together:** no two have the same ones. What both were to have is compared for each pair (3b).
- **A second player's word for cells that came** (divergence.md 4.5g) goes by the same: with an answer for cells each says what it and
  every member present there were both to have (`CellsProof::acts`).
- **Nothing that somebody holds may follow from how many other actions a frame had,** or from what became of one: whoever lacks them
  would have something else (@engine-architect). So a published value says its author's rank in the frame (world-model.md 6.6), a cell's
  beginning is numbered among those of its kind alone, and a push goes to everybody (8.1). `whoever_lacks_what_does_not_concern_them_has_the_same_places`
  in pe-world looks for more of the kind, with random frames.
- [I: none of this has run yet.]

### 4.1 Between members

- **Direct only** (scale fix 5.1, @design-reviewer's scale evaluation; rulings by @coordinator-opus with
  @fable-reviewer and @design-reviewer). An author sends each new entry to every member, and nobody relays it as a
  rule: with a relay, each entry crossed about n² links, about 190 Mbit/s up per member at 32 players with two hands a
  frame, against 35 without [V, pe-agree's scale_eval]. The old relay (`NodeConfig::relay`, local) is off by default.
  Equivocation proofs and self-test verdicts are still relayed once: they're rare, and must reach everyone. Without
  the relay, two things cover what it covered:
  - **Holes on a bad link** (A'). An entry the author's link doesn't carry shows as a hole: a gap below an entry
    held, or a head that a vote names. A hole is asked for by range after 150 ms, from the author alone, as long as
    the author's link to this member is healthy. Once that link is silent (nothing from the author for
    `outage_silence_s`, 0.3 s by default) or lossy (a hole on one of its chains needed asking for in the last 5 s),
    the wait is 40 ms and the ask goes to the author and the three best-linked members whose votes hold the hole,
    three more on each retry: never everyone, so a congested downlink isn't sent n - 1 answers. A link ranks by its
    member's ack delay (how long its votes take to name this member's entries). pe-net's Action lane is reliable
    (transport.md 3.3), so in the app a lost datagram costs a retransmission, not a hole; holes come from an outage
    past pe-net's idle limit, entries dropped unchecked or over budget, and dead pairs.
  - **A dead pair** (B): two members with no working link between them, as two machines whose NATs don't let them
    connect. **A dead pair is bridged by a RelayFor peer for entries and core messages alike.** When a member C has
    heard nothing directly from A for 120 ms (since it started, if never; `RELAY_QUIET_NS`), while other members'
    votes name a head of A's that C hasn't linked, C sends `RelayFor{A, on}` to the best-linked member whose votes show
    A's newest head, and repeats it every second. (Dead-pair item) C also asks when nothing of A's moves but A's link
    to C is silent past `outage_silence_s`: an idle A's head announcements are then all C lacks, and without them C's
    horizon holds at A's last one. That ask goes to the best-linked member (`link_rank`); one that doesn't hear A
    either refuses and is avoided for 10 s, and a forwarder C hasn't heard for 1 s is left for the next best
    (`RELAY_PEER_SILENT_NS`). A forwarder keeps its subscriptions, and passes on A's head announcements it takes
    first-hand (below), in either relay mode [V, `an_idle_member_across_a_dead_link_doesnt_hold_the_settled_frame`:
    10.25 s of settled-frame lag in a 10 s dark window before, 0.5 s after]. That member forwards to C what it gets
    first-hand from A: A's
    entries as `Entries`, and A's proposals, votes, timeouts and self-test reports as `Relayed{A, message}`, which C
    takes as A's (once: a forwarded message is never forwarded again, and a block fetch isn't forwarded). A, which
    hears nothing from C either, does the same for C, so votes cross the pair both ways: C's votes count in views A
    leads, and A's in C's [V, `across_a_dead_pair_each_ones_votes_count_in_the_others_views`]. Without the bridge a
    dead pair only costs the pair's own votes while q of n still forms, but a member with many dead pairs would
    become a non-voter, and votes sent only to the next leader (scale fix 5.2) would be lost across one.
    - *When:* 120 ms is more than a cut interval (0.1 s), so a pause between A's votes, which reach C every cut,
      doesn't start a relay, and less than the outage mark's `outage_silence_s` (0.3 s), so an outage's first
      entries aren't cut past before the relay starts (measured at n = 3 with 0.3 s: 38 of them void as late at the
      cut-off member). It relies on A's votes reaching C directly: votes sent to one member (scale fix 5.2) must
      give it another signal (@design-reviewer).
    - *Switching:* a head others' votes claim that C hasn't linked within about one cut lag (at least 0.5 s), while
      A is still silent, means the relay is slow: C leaves it (and doesn't ask it again for A for 10 s) for the next
      best. A new relay isn't judged for 1 s, since its first claim includes the hole from before it started.
    - *Off is slow:* C sends `RelayFor{A, off}` only after the direct link has delivered cleanly (heard, no hole)
      for 3 s.
    - *Caps:* a requester holds at most one relay per author, so n - 1 in all. A forwarder serves at most 16
      (author, requester) pairs, and refuses past that, or for an author it doesn't hear itself
      (`RelayRefused{A}`); a refused requester tries the next best. A forwarder that stops hearing A drops A's
      requesters and tells them so.
    - *A lying relay is harmless:* everything it forwards is signed by its origin and checked as if it had come
      directly, so a relay can only withhold or delay, which the switch and the timeouts cover. A forwarded
      message's fault is charged to the forwarder, never to its origin, and it doesn't mark the origin's link heard.
      The forwarder passes A's core messages on before checking them, so a forwarded fault may be the origin's:
      nothing may penalize a forwarder on one (pe-app uses faults only in its tests today).
    - *Not yet a seam:* pe-agree doesn't see the transport's link state, so "no link at join" is "nothing heard from
      A within 120 ms of starting".
  - *Measured* [V, pe-agree sim, release, `node_tests/no_relay.rs`; 120 Hz, two hands a frame; Late counts the
    author's Late voids at any member; delay is arrival at the watched member less the stamp, p50/p95/max ms]:

    | gate | relay off (5.1) | the old relay |
    |---|---|---|
    | the A-C link dead both ways for 10 s, n = 3 (2 seeds) | 0 Late; 34 / 46-47 / 204-294 | 0; 33-34 / 45-46 / 56-57 |
    | the same for 60 s, n = 3 | 0 Late; 33 / 45 / 313 | 0; 33 / 45 / 57 |
    | 10 s, n = 4 (2 seeds) | 0 Late; 33-34 / 46-47 / 302-333 | 0; 29-30 / 39 / 47-50 |
    | 10 s, n = 8 (2 seeds) | 0 Late; 34 / 46 / 254-298 | 0; 24-25 / 31-32 / 39-40 |
    | one member +100 ms and 5% loss on its links, n = 8 (2 seeds) | 0 Late; 117 / 128-176 / 385-483 | 0; 117 / 125 / 136 |
    | the last 50 ms before a pause lost to one member, n = 8 (3 seeds) | 0 Late; max 149-250 | 0; max 35-46 |
    | one member's downlink at 5.4 MB/s and 2% loss, n = 32 | 0 Late; 32 / 57 / 237 | |
    | votes across the dead pair, n = 4 | every vote cast crossed (14/14, 11/11) | |

    Before (A') and (B) (the relay off, nothing else), the same dead links voided 964-2,832 entries and held the
    final cut up to 11 s, and the lossy member's 19,237. Upload per member with two hands a frame falls from 12.44 /
    50.88 / 189.51 Mbit/s at 8 / 16 / 32 to 3.27 / 10.22 / 34.59 (`scale_eval`); healthy links send no more than
    with the relay off and nothing else.
- **Fetch by name.** A member does not report a cut through `final_cut`, issue a verdict under it, or offer it through
  `wants_roots`, until it holds every entry the cut names, void ones included. It fetches what it lacks from any
  voter; at least one honest voter holds each (model: the per-cut void-set property; d1 skips the fetch).
  (`wants_roots` went with the vote in F6, and `final_cut` in F6's cut retirement, 2026-12-17.)
- **Heads in votes.** Votes carry the voter's chain heads beyond the cut, so the next proposer learns what it lacks
  and fetches it before proposing; an entry an honest member holds is then included within a bounded number of cuts
  (model v0.2: bounded progress). The heads are hints (@design-reviewer, Medium 2):
  - taken only from a vote the core has verified;
  - fetched within the author's free pending slots and at most 256 at a time;
  - dropped after 5 s if no entry came;
  - never solicited, so the entries they name pass the author's rate budget like any other.

  Timeouts carry the same heads, beyond the member's final cut, as unsigned hints taken the same way (the outage
  rule, section 3): an abstaining member sends no vote, so its timeout is how the next leader learns of its backlog.
- **Votes and views** (@design-reviewer's High on 61e08c0d). A vote counts only for a held block and only in that
  block's own view; one naming another view is a fault. A vote that arrives before its block waits, at most one per
  voter. Votes, timeouts and proposals waiting for a parent are kept only up to 16 views above the member's current
  view, so one faulty member can't grow them without limit. Certificates carried in proposals and timeouts still move
  a member that is further behind.
- **Catching up after an outage** (M1 requirement, coordinator; @design-reviewer).
  pe-net retransmits Protocol messages through an outage shorter than its idle limit (5 s). Past that limit, or on a
  new connection, whatever was queued is lost (transport.md 3.2; @shader-lang). So:
  - A member re-sends its timeouts for its current and previous view every timeout period. The previous view's
    timeout matters: its certificate moved this member on, and the others may lack it.
  - t + 1 timeouts for a later view show an honest member is there. A member joins that view and times out in it,
    which only gives up voting in it.
  - A fetched block whose parent is missing too is kept, so a short gap fills in one round trip per block. A longer
    one is fetched by range (the ranged catch-up, below).
  - **A lost block fetch is asked again** (@item:primordial-engine/pe-agree-a-lost-block-fetch-is-never-re-sent-ord;
    @design-reviewer's Low 2 on 5d532552). A block fetch goes out once per block, and a fetch lost on a link that has
    just come back would otherwise leave the gap open for good: every later proposal's parent is a block the member
    already holds without its parent, so nothing asks for the gap again. Each tick, while a gap stays open, the member
    re-sends the fetch of the lowest block it lacks below the block it is committing, and below each held block whose
    parent it lacks (at most 4 gaps). The first re-send comes 1 s after the gap is seen, then 2, 4 and 8 s apart while
    the same gap stays lowest; a new lowest gap starts the back-off at 1 s again but keeps the earlier due time, so
    gaps that keep changing (orphans from a faulty proposer whose parents nobody serves) can't put a re-send off for
    good (@design-reviewer's L1 on aec278df). Orphans count oldest first. A gap filled within a round trip sends nothing
    extra. A longer honest catch-up (a chain of missing blocks, one round trip each, past 1 s) re-sends about once a
    second for a gap the ordinary fetch has just asked for: the price of keeping the due time, and harmless
    (@design-reviewer's nit on e2c351fc). The set of blocks asked for is pruned at each commit to what is still needed (the blocks held without their
    parent and the gaps), so ids nobody serves don't accumulate.
    - Tests (pe-agree): n = 3, one member cut off for 2 s, the first fetch it sends afterwards lost. It catches up,
      and the final logs match (without the re-send it stays at its last final frame for good). Runs with nothing lost
      (n = 2, 3 and 4, and 16 runs with blocks reaching members before their parents) re-send nothing.
  - **The ranged catch-up** (v0.1.3, the block-fetch cliff; @item:primordial-engine/v0-1-3-a-member-dark-for-25-s-never-finalizes-ag;
    @world-chunks' and @fable-reviewer's rules). Walking a gap back one block per round trip falls behind for good once
    the round trip is longer than the cadence (0.6 s a block at 300 ms each way, against 10 blocks a second made), and
    holders used to keep only their last 256 committed blocks (about 25.6 s), so a member dark longer never finalized
    again [V, pe-agree core sim]. So:
    - Members keep the proposals of their committed blocks by encoded bytes, up to 64 MB (`BODY_BYTES`, a local
      setting, `body_bytes`, that tests lower; about 1-2 h at n = 3-8, 764-1,655 B a proposal [V, @world-chunks]), and
      serve them to block fetches. The last 256 headers stay as before, for deriving leaders (section 7).
    - While a gap stays open past 1 s, the member asks one holder at a time, in key order, for the committed blocks
      after a block (`FetchAfter { after, height }`): first its committed block, then the last block it took in. The
      next holder is asked on the re-send back-off (1 s doubling to 8 s) when an ask goes unanswered or brings
      nothing. Block fetches and ranged asks go between two members only, never forwarded.
    - The holder answers by `height`, oldest first, up to 64 KiB (`RANGE_BYTES`, at least one block; about 85 blocks at n = 3: each answer reaches the
      node as one burst of finals to judge): `Blocks` with
      its committed blocks after `after`; `Blocks` with none when `after` is its committed block or `height` is at or
      above it (the asker is level or ahead), or when its block at `height` isn't `after` (not on its chain: the last
      block taken in is only certified, and a holder's word is unsigned, so this is no fault); `NotKept` when
      `height` is below the first body it keeps. The block just below its first body counts as kept. An answer carries
      at least two blocks when there are two (the asker feeds all but the last). A holder sends one requester at most
      four full answers' worth a second (`RANGE_SERVE_BYTES_PER_S`, 256 KiB), on the current epoch and ended ones
      alike: a 41-byte ask brings up to 64 KiB back, and an honest asker asks once per answer or back-off
      (@world-chunks' M2 and @fable-reviewer's M3 on b5f27d065). An ended epoch whose bodies are trimmed away, or that
      was dropped past the 8 kept, answers `NotKept`.
    - The asker takes an answer only from the holder asked, for the block asked from, and only whole: the chain starts
      on that block, links at consecutive heights, and each block but the last is signed by its proposer (a member,
      on this line), certified by the next one's `parent_qc`, and its timeout certificate, if any, checked. It feeds the blocks in oldest first as an epoch
      certificate's are (marked fetched), all but the last, which nothing in the answer certifies; the last one's
      `parent_qc` is taken in as any carried certificate. The two-chain rule commits as it goes, about one block
      below the last block fed, and each commit prunes, so a long catch-up holds one range at a time and its finals
      reach the node range by range. Progress (a higher block fed) asks on at once, from it, of the same holder.
    - When every other member has answered `NotKept` to an ask from its committed block since the last progress, the
      member can't catch up in this session: `AgreeEvent::CannotCatchUp`, once per session. Empty answers never count,
      so a slow holder or a member that joined later never tells a healthy member that, and neither does an ask from a
      block taken in but not committed (it may be off the holder's chain). pe-app puts it on the status line for the
      rest of the session: "Your game fell too far behind to catch up: the other players no longer keep the part
      you missed, so your game can't confirm it matches theirs. Leave and join again to keep playing with them."
      Its entries still reach the others, who confirm and apply them, and they go on finalizing without it, shown in
      pe-agree's node sim and in pe-app (at the measured step cost and at a fixed 4 and 9 ms). On this fix's red, two
      members of three stopped when the third returned stuck; the told state isn't what stopped them. At node level it
      was P2-2's backlog cap holding every leader's cut below its parent, fixed on main 10c8cd1ea. In pe-app, at some
      step costs, an on-time member's re-run of the returning member's backlog never swapped in, so the two lost their
      quorum; fixed by the told-row freeze fix (a member back from 40 s dark no longer freezes the other two) [V]. The
      two still stand still while that backlog is admitted: 12.6 s from 43 s (753-757 frames, the same at the
      measured cost, 4 ms and 9 ms, three runs each), down from 24-33 s before B2 gave the outage allowance to a
      backlog that comes first by another path [V].
    - A block at or below the committed height is history: after the certificates it carries are taken in, it is
      neither kept nor a reason to fetch its parent, or one old proposal delivered again would walk fetches down the
      whole kept history (@fable-reviewer's M1 on b5f27d065).
    - Orphans whose parent arrives are taken in from a work list, not by recursion, so a gap filled under a long
      chain of them can't overflow the stack.
    - Tests (pe-agree, core sim): one member dark 4 s behind a 300 ms link, 30 s on good links, and 100 s at 20 cuts
      a second (about 2,000 blocks, several ranges) finalizes again with the others; an answer that doesn't start
      where asked, doesn't link, or is for another block is refused whole, and the honest one taken; with holders
      keeping about 2 s, a member 30 s dark is told it can't catch up once, only after all three said `NotKept`, and
      the others go on; an old committed block delivered again fetches nothing; a member asking every tick gets at most
      the serve budget. Node sim: a member dark across a `Leave` (about 320 blocks of the ended epoch) finalizes
      again; an ended epoch trimmed or dropped answers `NotKept`; a member told it can't catch up leaves the others
      finalizing; one of three dark 60 s is level within 4 s, its finals reaching the node range by range. pe-app:
      one of three ball-pit members dark 40 s at the default `keep_s`, its links returning 2 s apart, finalizes to the
      present with no divergence; with every member keeping 16 KiB of bodies, the same member is told once and stays
      behind while the other two finalize to the present with no divergence, damage, failed rung or void, at the
      measured cost and at 4 and 9 ms, member 0 standing still at most 15 s (red: before the told-row freeze fix the
      two stop short of the present, at the measured cost and at 4 and 9 ms; before B2 they stand still 24-33 s).
  - Tests (pe-agree): a 2 s partition at n = 4, once with one member crashed and once all honest, at core and node
    level. Messages sent during the partition are never delivered. The line resumes, and the final logs match.
- **Hint shares.** Each voter gets its own share of the hint slots (256 / n), so one voter flooding heads can't
  crowd out another's.
- Never treat "the entries stamped in [floor, cut frame)" as "everything the cut includes" (coordinator).

## 5. Holds, the final log, events

- `hold_votes_from(frame)` and its release: no vote for a cut at or past a held frame until released (logic.md 6.2).
- `final_entries(from, to)`: the final log between two final cuts, in agreed order (stamp, then the seeded rank),
  for rung 1's replay, the fault bundle and the merge.
- Events are `pe_seams::AgreeEvent`; below-quorum events (`QuorumLost`, `Unconfirmed`, `LineDiverged`) are v1's.
- **A cut's root is over its own final log** (pe-seams v1.6 `EntrySource::entries_of_set`, the entries of a set, exact
  by its heads; @harness-eng's pipelined-void finding, coordinator). For a cut handed out for roots, or the final cut,
  the entries returned at each frame below the cut's frame are exactly what the final log yields there if the cut
  becomes final: the same entries, verdicts (back-stamped, forks, the membership rules) and order. The answer is computed from the
  cut's own ancestry, never from local in-flight state: each block from just above the final cut up to the cut's is
  judged against its parent, as at finalization. Below the core's committed block, which the core prunes, the walk
  continues through the final blocks still waiting for their entries. So two candidates at one height each get their
  own answer, and an abandoned cut changes nothing.
  - Why: with pipelining, cut N+1 goes out for roots while cut N is in flight. Filtering `entries_at` by the cut
    applied entries that N+1 voids as late against N's frame (S3's pending rule only starts at the *final* frame),
    and it ordered the cut's newly effective entries after the final ones rather than in the final log's order.
    Either way, the quorum would certify a root the final log doesn't yield.
  - The d1 rule counts from the previous final cut: a candidate goes out for roots only when this member holds
    every entry its whole uncommitted ancestry includes, not only the newest segment; the rest is fetched first.
  - A cut can be final on the line before this member holds its entries (`AgreeEvent::CutFinal` comes first);
    `EntrySource::final_cut` reports it only once they are held. A driver that reads `final_entries` must do it
    from `final_cut`, before `Replica::finalize` lets the trim pass. (`final_cut` and `finalize` went in F6's cut
    retirement, 2026-12-17: no live source gives a final cut since F6.)
  - *Read out over ticks* (v0.1.3, the on-time ticks after a long return; **M2 F6: gone with the final queue.** The F6
    follow-up removed its leftover budget, `APPLY_PER_TICK`, `Node::set_apply_per_tick` and
    `Node::max_applied_per_tick`, which nothing read. The rest of this item is the v0.1.4 record.) Each final cut whose entries are held is
    judged in one walk, then read out of the log, at most `APPLY_PER_TICK` (5,000) entries a tick for all of them. The
    final queue's cuts that can be judged are read out in order (each judged from the cut queued before it, with the
    chain highs the read-outs before it gather) and published together in the tick the last read-out completes, as one
    call published them all before: the final heads, the final log, the voids (back-stamped ones included), the pending
    counts and any epoch switch, cut by cut, in the order an unsliced finalize uses. A cut that names an entry not held
    ends the batch, as before, and the batch takes only the cuts queued when its read-out began, as one call saw them:
    the cuts that go final meanwhile form the next batch, so under a stream of final cuts finality lags by a batch and
    never stops. Until then the cuts stay in the final queue, the state a cut waiting for an entry is
    in: `final_cut` and every read of the final log answer as before them, and `would_land` answers `None`. The cuts
    that went final together reach the replica together: pe-replica's driver finalizes the newest final cut, and
    handed the first of two such cuts alone, it re-based on it and the second started a held-over re-run of the whole
    backlog, with a fault when its base was past the entry log's cap [V, pe-app's join row]. A cut that ends the epoch
    clears the queue, and what was read out behind it goes unpublished: a defence, as the core never queues a cut behind
    one that ends the epoch (the cuts after E carry E's heads and aren't reported). The judge spends the allowance
    too, so a cut of 2,500 to 5,000 entries publishes a tick later than before. The judge walk isn't bounded (about
    0.3 us an entry [V]), and the publish stays linear in the cuts' entries: one cut of a 5-minute backlog (55,094
    entries) published in 44-48 ms on the development PC [V, one run], against ~205 ms for its whole finalize in one
    tick before. Rows (node_tests/sliced.rs): a member reading cuts out 7 entries a tick finalizes the same log as
    members reading them out at once, after a long return, with a fork arriving mid read-out, and with a Leave whose
    cut, read out over ticks, switches the epoch; it publishes the queue's judgeable cuts together; and the cuts that go
    final during a batch's read-out are published in the next batch.
  - Tests: the root = final log property over every rooted cut that becomes final, in sims with late authors,
    partitions, slow and jittery links; pipelines three deep, abandoned cuts (one whose replacement includes an
    entry below the abandoned cut's frame) and blocks that reach a member before their parent each occur in them.
    Two reds: the old filter, and the old filter in the final order without verdicts; each fails.
  - **A cut doesn't name its block.** Two blocks can carry a byte-identical cut under different parents (a replacement
    parent after a view change, in a quiet world), and their answers can differ. The lookup takes the votable
    proposal first, the block a vote goes to; for any other cut held under two parents it answers `None` rather than
    guess, and counts it (`Core::shared_cuts`, asserted 0 in pe-agree's sims; the harness should assert it too). If it
    ever fires, or after M1, `Cut` should name its parent or block (a seam change for @engine-architect;
    @design-reviewer, @harness-eng).
  - The log and its indexes (`ChainLog`, `by_ref`, `arrived`) grow for the whole session; pruning them is open work.
    The root cache (`entries_of_set` above the final cut) is kept while the final block and the cut's ancestry stand:
    each call walks the ancestry again, judging nothing, so a commit that abandons the cut's branch, or a second block
    carrying the cut under another parent, answers as a fresh build does. An entry arriving keeps it: the cache is
    built only from a complete ancestry, and a later entry can't change a complete segment's verdicts (a fork adds
    only a void for the fork). Before v0.1.3 every insert dropped it, and at two players with nothing final for
    minutes each entry rebuilt the whole unconfirmed span (the 5-minute absence). The cache holds copies, so a future
    prune of entries above the final cut would make a cached answer differ from a fresh one: such a prune must drop the
    cache too (@fable-reviewer). The range index
    (`by_seq`) is pruned with the kept frames: each chain's rows for final entries stamped below `kept_from` go
    (@design-reviewer's Low 2, @engine-architect's Low 1), only those at or below the chain's head in this member's
    final cut. Since P2-1 nothing is late, so an entry not final yet is asked for by range however old its stamp: an
    honest member back from a long dark spell, or one whose flush was shed from a peer's unverified queue. An index
    pruned past it answered from a higher seq, and the hole never filled: a flush of about 35,000 entries (292 s of
    hands held) stalled for good at one seq (v0.1.3 P2-4's measurement) [V]. A member behind on entries already final elsewhere (deaf
    for a while, as against mute) gets them by id from what the final cuts name, not by range: with `keep_s` at 2 s,
    one of four members deaf for 5 s took 1,347 of its ~1,800 missing entries by id and was level 4 s after [V]. A range
    answer still starts above the asked seq when the server lacks it: under loss its later entries are what the asker
    lacks too (answering only from the asked seq left a member dark on a 20 % lossy link final at frame 24 for good
    [V]); such answers are counted (`AgreeStats::range_answers_above`, S3 v1.25, logged by pe-app at most once a
    minute).
  - Open (@design-reviewer, not blocking): a Byzantine voter can fill an author's four vote-only
    claim slots with fabricated chain ids until checked entries reach them; a genuinely new chain of that author is
    then not claimable from votes until one of its entries arrives directly, which is fine while entries are
    broadcast.

- **No entry is late** (S3 v1.20, S2 v1.15; the user's stamps-alone ruling, v0.1.3 design note 2.3 and 5; part 2,
  P2-1).
  - *Pending entries are served.* `entries_at(f)` holds every entry held here and stamped at `f`: final, predicted
    and pending alike, along each chain's linked prefix. An entry past a hole or a fork in its chain is held but not
    served until the chain links to it: it may turn out back-stamped, and served early it would cost two re-runs
    (@fable-reviewer's M2 on 67e61e31b; the code always did this, the text said otherwise). The order is a function of
    the frame's set alone (the seeded rank, then author, chain and seq), so what is final here never reorders a frame.
  - *The admission frame* (S3 v1.20, start v6; v0.1.3 note 2.3; @fable-reviewer's M3 on 67e61e31b). An entry stamped
    below its author's latest admission frame, the frame of the reconfiguring cut E that admitted it, has no effect:
    the membership rules void it as `BeforeAdmission` before any other rule, and it is never served. Strictly below:
    an entry stamped at E's frame is effective. A member from the line's genesis has no admission frame. Before
    v1.20, `Late` at the first cut after E did this; the horizon leans on it (a joiner counts from E). Every member
    records E's frame at its epoch switch, and a joiner takes every member's from its start record (start v6), so
    all decide alike. It holds on any chain of the key: an honest key that left has every entry before its `Leave`
    final by then (a cut includes a chain's prefix), so on a chain from before only entries signed after leaving, or
    a removed key's unsent ones, meet it (a removed member's unsent actions have no claim; @fable-reviewer agreed).
  - *Changes at any depth.* An entry that arrives stamped below the final frame changes its frame:
    `take_changed_from` reports it, below the replica's floor and below the horizon too. The replica routes it
    (rollback, a background re-run, or its last resort).
  - *Final at its stamp.* The first cut whose head passes a pending entry makes it final at its stamp. A cut's own
    log (`entries_of_set`) holds, below its frame, every entry it includes at any depth: for the final cut or an
    older final one, the final entries its heads include, so an entry made final only by a later cut is not in an
    older cut's log.
  - *`submit` never refuses `TooLate`.* `BelowOwnStamp`, `NotNext` and `AfterLeave` stay (they catch this machine's
    own bugs).
  - *The history horizon* (`horizon()`): the lowest, over every present member and every chain of it held here, of
    the highest stamp its contiguous prefix reaches (through the final head, or the linked head beyond it). A member
    with no chain held counts from its admission frame, or else from the first frame this member knows (the line's
    first cut, or E for a joiner): a member that never inputs (an agent-only seat) holds it low rather than `None`,
    which would leave the replica no re-runs (@fable-reviewer's Low on 67e61e31b); once its announcement names no
    chain at all, it counts from that announcement's next-stamp frame (P2-6'), and so does every chain held for it
    (all from an earlier membership: an empty list means its Node has signed nothing, and a Node starts only at
    genesis or behind a new `Admit`; the log keeps a departed author's chains). Once a chain of the author's reaches
    its current admission, its chains from before, which its announcement doesn't name, count for nothing (v0.2.1, the
    12-21 test's point 2: a key admitted again that plays named only its new chain, so its old one held the horizon at the
    admission for as long as it stayed). An entry of such a chain that arrives late is taken as any departed author's
    is: served at its frame and reported as a change there [V,
    `a_late_entry_from_before_a_kick_is_taken_alike_with_the_key_back_or_gone`]. The horizon never goes back. A chain
    held through the head its author last announced counts from the announcement's next-stamp frame instead, and a
    chain the author announced that isn't held at all counts from its admission; this member's own chains count from
    its own next-stamp frame (P2-3, below), except across a gap (M3 A8). A re-base below entries that have left memory
    leaves one in the member's own chain, and its horizon stays where that chain stops linking until the gap fills: were
    it passed, a re-run would read those frames as whole and build a world without what this player did. The gap is
    asked of the other members, best holders first, and never given up. If nobody holds it, the member's settled frame
    stays there, it signs no frame above, and it reports the stalled relink after 30 s (row
    `a_gap_in_a_members_own_chain_that_nobody_can_fill_holds_its_settled_frame`). Its own chains from before its
    current admission don't hold it: no announcement names them any more.
  - *An unfilled hole* (M2's written limit; @coordinator-opus's rulings of 2026-12-16 and 12-17, with
    @engine-architect and @fable-reviewer). An author that signs an entry over a hole on its own chain, stamped below
    its announced next-stamp frame, and never fills the hole has broken its promise: every member holding that entry
    raises `BrokenPromise` and from then on counts the author by its linked entries alone (its announcements no longer
    lift its chains; node.rs `member_horizon`, the broken-promise filter). While the author goes on signing in order,
    its linked head carries the horizon on (its in-order entries, if they reach the far seq, equivocate: a proof too);
    once it goes idle, the horizon of every member holding the entry stays at its linked head [V, pe-agree
    `an_entry_over_a_hole_never_filled_is_never_served_nor_listed_after_its_author_is_kicked`]. Nothing in agreement
    bounds that hold, and no timer may, since there is no agreed now: machines would disagree about whose entries count.
    The author's removal ends it. In pe-app that is the split on proof (app.md 4.1e): the game of any admin holding the
    proof signs `Remove{X, Split}` at once, with no person acting [V, pe-app
    `an_unfilled_hole_splits_its_author_off_and_the_others_settle_past_it`, three machines over loopback; red with the
    split ignoring a broken promise, the settled frames stay at the hole]. When no member holding the proof is an
    admin (version A's limit), it lasts until an admin kicks the author, and the settling line names the author to
    the admins meanwhile (pe-app settling.rs, M2 F6 piece D). What waits is only what waits on the settled frame:
    pe-api's settled outcomes, the news lines and the cut log's settled pair. Play and the world don't. A far entry
    stamped at or above the author's announced next is no proof: the hole looks like honest loss, its seqs are asked
    of every member and nobody answers for them. When the author's announcement names the far head, the horizon holds
    at its linked head all the same, since a gap the author signed for is never given up [I, `member_horizon`]. There
    is then no split: the hold lasts until the entries arrive or an admin kicks the author. The settling line names the
    member holding the horizon whether or not it is proven (pe-agree's `horizon_holder`): "Changes aren't settling:
    waiting on Player X." It tells no one to kick (M3 A8): a kick throws away what the member did while
    away [V, read settling.rs].
    **Nobody is judged before the membership is known.** A joining player's node knows only the session's first members
    until its world is in, and after a re-base the entries that let somebody in again may still have to link. Until
    then a player who left and came back looks like a member since the base, and an entry of its first game contradicts
    what it announces now. So a node that waits for its base or relinks raises no `BrokenPromise`, neither from an entry
    nor from another member's proof. The entries are taken in, and the author's next announcement is checked against
    them (rows in pe-agree `promise_wait.rs`).
  - **An absence's backlog has a rate of its own** (M3 A8, 1d; local, no consensus). Entries stamped below an outage
    mark (the receiver's own measure of a link's silence) are checked at 16 times one author's rate budget
    (`BACKLOG_FACTOR`), not 2 times, and a range that starts below the asker's mark is served at that rate too: about
    4,000 entries a second at 60 Hz. Before it the receiver's check budget was the lower of the two limits.
    - **An absence buys its own length, once** (@world-chunks): the silence at the author's full rate, from each sender
      that brings that author's entries, and for the asker every member's work over it. A joiner's import buys what the
      members did since its base. Past that the ordinary budgets apply, so neither forged entries nor repeated asks
      below a mark, which stands for the rest of the session, get the faster rate for good [V
      `an_absence_buys_its_own_length_at_the_faster_rate_once`].
    - **How fast a return is:** one chain comes an answer of 256 entries a round, about 200 ms at a 100 ms round trip
      with the gap's wait and the disk read, so 1,250 entries a second. An hour of one player's hands then takes about
      6 min at 2 players, and about 12 at 8, where seven ask for it at once [I, arithmetic; not measured yet].
    - **What is new goes first,** at every place an entry can wait: what a tick's ingest budget leaves, what a sender's
      check budget leaves, and what an author's own budget leaves. At the tick the backlogs come last, and
      between ticks they take at most half the budget. Order holds within a chain, so a returner's new actions are
      taken at once if they are on another chain, and nobody else's wait for a returner's backlog. Two returners' own
      backlogs share: what a sender's check budget leaves is checked with the senders in turn [V
      `two_backlogs_are_checked_in_turn`], but what a tick's ingest budget leaves is one queue in order of arrival, so
      one's flush can delay the other's there.
    - **The allowance goes first:** a backlog spends its outage allowance (above) before its author's tokens, which stay
      for what the author does now. A backlog past the allowance (several absences with little delivered between them;
      the allowance is the longest one's) waits in the author's own queue, where a chain that starts after the mark
      goes first too.
    - A later silence only raises the mark, so it doesn't slow a backlog under way. What the author did before that
      silence and is still unchecked counts as backlog from then on, unless its chain already waits as new (about 2 s
      at a full queue [I]).
    - The ingest budget a tick still bounds the work: a slow machine takes the backlog in more slowly, never with
      longer ticks.
    - [V, node_tests: `ten_minutes_of_backlog_is_checked_within_seconds_and_a_short_drop_does_not_slow_it`,
      `a_returner_s_new_action_goes_ahead_of_its_backlog`,
      `a_returner_s_new_action_goes_ahead_of_a_flush_the_tick_s_budget_holds_back`,
      `a_new_action_goes_ahead_of_a_backlog_past_the_allowance`, `a_backlog_does_not_hold_up_another_member_s_actions`,
      `what_an_absence_missed_is_served_faster_than_the_rest`.]
  - *Head announcements* (`Wire::Heads`, v0.1.3 P2-3, design note 2.3 and 5; consensus v19). Every 250 ms, and at once
    to a peer heard first or again after a silence (past `outage_silence_s`; a link back, @shader-lang's pe-net audit
    L1/L2), each member sends every other member its chains' heads (its current chain and every one it closed since its
    admission, at most 8; 2) and its next-stamp frame: the highest of its current chain's last stamp, the frame after a
    closed one's, the highest frame its driver passed to `stepped`
    (S3 v1.22: the driver stamps nothing below it; pe-app clamps its stamps there) and its admission frame. `submit`
    refuses an entry stamped below this next-stamp frame as `BelowOwnStamp`, so an honest member can't break the
    promise whatever its driver stamps (the split-on-proof item: a broken promise is proof that removes its author;
    app.md 4.1e). The next-stamp frame never goes below the highest one this node has announced, which it remembers:
    a re-base to an earlier frame, or an earlier `Admit` of it arriving late, lowers its admission frame while the
    others keep the announcement. That memory lives in the running node only: if restarting in place (`Rechain`) is
    ever built, it must be saved and restored, or a restarted honest member could stamp below a promise made before
    the restart and be split off. Today a restarted game comes back only behind a new `Admit` or a `Return`. Signed by
    the author (domain `pe.agree.heads.v2`, with the line), taken from the author itself or forwarded on the relay path
    (dead-pair item: a dead pair's forwarder passes on the announcements it takes first-hand, once), at most one
    checked per 100 ms per author, never one whose next-stamp frame is below the last taken, and never one below the
    author's current admission frame (the signature doesn't bind the admission). A forwarded copy is taken only if
    its next-stamp frame is strictly above the last taken, so a forwarder can delay an announcement but not forge
    (a bad signature faults the forwarder), rewind or replay one; a forwarded copy taken is a life sign of its
    author's (`last_heard`) [V, `a_forwarded_head_announcement_is_taken_only_if_signed_and_moving_forward`,
    `an_announcement_from_before_the_current_admission_is_not_taken_forwarded`]. **It names the admission its game came in
    by** (`back`: the stamp of its `Admit` or `Return`, or 0 for a member since the start): it speaks of that game and of
    no earlier one of the same player's. A member that doesn't know yet that the player left and came back would hold it
    against the entries of the earlier game, a proof that splits an honest player off for good. So one counts only if
    - `back` is where the author's membership opened here;
    - or no opening is known here, and `back` is 0 or below this member's base, whose starting table holds it;
    - or `back` is an `Admit` in the fold, an admin's at its place, that opened nothing, above where the membership starts
      here, and this member holds no entry of the author's stamped between the two on a chain the announcement doesn't
      name. Two admins can let a player in at once, and its game may go by the later one for good. Where such an entry
      is held, or comes later, the author's leave is still missing here, and the announcement doesn't count (any more).
    Any other is ignored: no promise, no relay, no life sign, and the one held before stays, which names the ends of the
    chains it knew. A relayed proof of a broken promise is judged by the same test, and its entry is taken in either way.
    **Those before the newest hold as well** (`node/promises.rs`): they are kept while anything that the newest names is
    missing here, at most 32 of an author, spread over the whole time, and every entry that comes in is held against them too.
    An honest player's entries keep to all of them, late or out of order [node_tests/promises.rs].
    Only entries stamped from the later of the membership's start and `back` on can break the promise. The author names
    what it was told as it joined, whatever base it takes, or 0 if it was told nothing. It never takes over a newer opening
    from its own fold: that one is another game's of the same player's, and an old game that still runs, cut off, would
    speak for the new one. Only an `Admit` its own fold holds and finds void gives way to the `Admit` that stands, and not while
    the membership folds again after another base, when that admin's own admission may still be missing.
    An author that lies in it is ignored, as one that sends none is. Two limits: a player whom an admin admits once more in
    play can name that `Admit`, and what it back-dates to before it is no proof then; and a member that holds nothing yet of
    the author's earlier game can't tell that its leave is missing [V: node_tests/promise_wait.rs, returns.rs]. The announced heads count as
    known seqs for the range refetch: a lost tail is fetched, and a gap the author signed for is never given up, unlike
    one only votes claim. Cuts stop in a stall and an idle author's last stamp would hold the horizon for good; the
    announcements go on. The signed next-stamp frame is kept as sent (the never-back check compares signed values)
    and is no fault however far ahead: an honest one sits a stamp lead (up to 3 s) past the present. The horizon counts
    it at most up to the receiver's present plus the frame tolerance, as `Progress` is clamped, and not at all before
    the receiver has a present, so one lie moves the horizon no further than that. A false one within it breaks the
    horizon's promise for that author's later entries: one below the replica's tail fails the base rule, and with no donor until the entry log on
    disk serves those frames (P2-8) the replica repairs at rung 2 (@engine-architect's L3). Honest drivers can't make
    one, as pe-app clamps its stamps (row: no own entry below the floor through a rung-2 repair). The current chain's
    head is the higher of the linked head and the last own entry, and a chain held only as a final head (a joiner's
    import) counts as held through. A false signed head is asked for for good, within the refetch's bounds (the
    back-off caps at 16 times the retry, to the author and a few peers); in the row where an author signs its chain at
    seq `u64::MAX`, the members lied to finalize as before and the liar's own finality stalls [V]. An announcement of a
    member that left is dropped. Known limit: after a restart an author
    knows its old chain only as far as its save, so a peer holding less than its true head can let the horizon pass
    the rest (speed only, and rare). Tests (node_tests/stamps.rs): an idle author's announcements let the horizon pass its last stamp
    (red: the horizon stays at its last stamp, frame 60 against a present of 240); a lost tail in a stall fills
    within a second (a guard: the stalled view's timeouts carry heads too).
  - *Frame signatures* (`Wire::FrameSig`, S3 v1.26, M2 F1; @fable-reviewer's design note "frame signatures replace
    the vote", draft 4c, sections 2 and 4; consensus v21). Beside the vote, changing nothing it decides. Every
    `sig_every` frames (a must-match world setting, 120, rounded to the nearest multiple of the cut grid at the rate in
    force: pe-seams `sig_interval`, so 117 at 90 Hz; a rate change moves signing to the new interval) a member's driver passes `sign_frame` its own state at that
    frame: the set digest (pe-seams `set_digest`: per chain with an applied entry, the chain, its last applied seq and
    that entry's id) and the root. The member signs (domain `pe.agree.framesig.v1`, with the line; the frame, digest,
    root and a revision) and sends it to every other member; the same frame, digest and root again sends nothing. A
    revision is `boot << 32 | n`, `boot` a start counter the driver keeps durable, so a restart never signs two roots
    under one revision (pe-app keeps it beside the identity file, synced before use; a damaged file starts again from
    the clock's seconds since 1970, above any count of starts, and counts on from there). A signature is taken only from its signer, a member of this epoch (F4 makes it "a member at
    the frame"), on the grid, from 300 signature frames behind the receiver's present to 10 ahead, within its sender's
    budget (32, one more each 250 ms), at most 8 digests per signer and frame (the lowest revision goes first); a bad
    signature is a fault. Per digest the highest revision's root is kept, and two roots under one revision are
    `SigEvent::Misbehaviour`, the first kept. Each member compares every pair, a third party's too: at a frame both
    signed, a shared digest with equal roots puts the pair in step there, a differing root desyncs it; a pair's state
    follows the newest frame it compared, a match below that is `SigEvent::Late` and changes nothing, and a desync
    clears only when a later frame is in step. No shared digest for 3 signature periods makes a pair that isn't
    desynced "catching up": one of them lacks entries, which is no fault. `pair_states()` gives every pair, and
    `sig_events()` the changes, from a bounded queue: `sig_events_dropped()` (S3 v1.27) counts the events dropped past
    its bound, and when it rises a reader reads `pair_states()` again. An own signature off the grid in force is
    refused and counted (`AgreeStats::sig_own_off_grid`, S3 v1.28): after a rate change, until the replica's grid
    follows it, which it doesn't yet (the replica's cut grid doesn't follow a rate change either); pe-app logs it. A departed member's pairs and held signatures
    go with it. For a joiner's donor (F5), `sign_on_demand` signs one point of the member's own (a kept state, off the
    grid as often as not) for one asker: not sent, not kept among the shared signatures and not compared, and the
    same point gives the same signature again. On the replica's side (pe-replica, S2), the live step records the
    state's absolute heads at each signature frame with the root it took there, a re-step or a re-run's swap records
    them again, and `sig_points` hands the driver the frames due under the three signing rules; `sig_point_at` serves
    the donor's point. Tests: pe-agree sigs_tests.rs and node_tests/frame_sigs.rs; pe-replica peworld.rs (frame_sigs),
    restore.rs and preview.rs.
  - *Awaited members* (`awaited(frame)`, S3 v1.23; v0.1.3 P2-6', the user's U3 (b), 11-30): the present members,
    this one aside, whose part of the horizon (the lowest over their chains, as above) is below `frame`: this member
    can't yet count everything they stamped before it as held. A silent member stays awaited at a frame past its last
    stamp; a live one stops being awaited about a round trip plus an announcement period after a frame, one that has
    signed nothing too (its announcement names no chain and counts from its next-stamp frame, as an idle author's held
    chain does; before, it counted from its admission and was awaited for good, @fable-reviewer's M3), and one
    admitted again under the same key that makes no entry, whose old chains are still held (@engine-architect's Low). v0.1.3 carries
    no old-epoch entry past an epoch's end (the epoch carry was dropped), so an inviter holds its `Admit` while
    `awaited` at the frame its joiner was first ready isn't empty (app.md 4, "A join waits for a silent member"). A
    member that goes silent after the last frame the inviter counted at, before E is final, isn't caught (a long
    wait is counted again from the present when it clears): a known limit with the wait itself,
    which the user accepted for v0.1.3 testing; M2's frame signatures remove the guard. Rows (node_tests/stamps.rs): a
    mute member is awaited past its last stamp and live ones are not; a live member that has signed nothing is not
    awaited; (node_tests/silence.rs) an idle member rejoined under the same key is not awaited for its old chains.
  - *Retention for the replica's history* (`keep_from(tail)`): entries from the tail on are kept, down to the time
    cap (`keep_s`); the byte limit doesn't trim at or above the tail. Below what is kept, the entry log on disk
    serves them (`entries_spilled`, P2-8, next).
  - *The entry log on disk* (P2-8; `pe_agree::spill`). Every frame `trim` drops from memory is first appended to a
    local log, and `entries_spilled(f)` and `entries_of_set(cut, f)` below `kept_from` read it back: the frame's
    final entries from disk, with any made final there since it was spilled (and, for `entries_spilled`, the pending
    ones served at it), in `entries_at`'s order. It covers every frame from where the first trim began, empty frames
    included. It is a cache of this session on this machine: nothing synced, never recovered after a crash, never
    sent, and members may differ in it (with or without one, or with more or less of it). A local setting
    (`Node::with_spill`); pe-app keeps one per session under the per-user data folder (`spill/<pid>-<nanos>`), removes
    it when the session ends or the process quits, and sweeps a crash's leftovers a day old at start-up, skipping
    folders a live session holds. What it keeps is the next item. Segments (8 MiB) go whole, and their frames read
    `None`, never part of a frame. A failed write or read stops it for good. Its index in memory is one 24-byte row
    per frame with records (none for an empty frame), plus one run per frame appended again: so it follows the bytes on
    disk, not the session's length, about 2-6 % of them with a few hand entries a frame [I] (96 KiB for 3,600 frames of
    4 entries, 5.1 MB on disk [V], `tests/spill_std.rs`). A frame is read with one read per run, through a handle per segment kept open (about 4 us
    a frame in release on the development PC, the first read of a segment up to a few ms [V]).
    Its file calls, and the deferred store's, are timed (S3 v1.30, `Agreement::disk_io` and `AgreeStats::disk_io`: per
    store and kind of call, the count, the time, the calls over 5 ms and the longest). pe-app's tick trace writes each
    tick's and each second's disk time on the simulation thread (`disk_ms`), so a tick held on the disk names itself.
    Agreement ticks of 0.12-1.9 s with no CPU were seen in release runs on the development PC, with the spill's per-tick
    append the strong suspect [I] (the agreement-tick stalls item). So pe-app's spill is threaded
    (`Spill::create_threaded`): a writer thread of its own creates, appends and removes in order, and a frame trimmed
    from memory is in the spill, pending or on disk; a pending one is read from memory, a written one from its file on
    the simulation thread. Its writer's calls are timed apart (`DiskIo::spill_writer`). A writer behind by more than
    64 MiB (`PENDING_CAP_BYTES`, about 15 minutes at the largest measured rate, far past a 2 s stall) breaks the spill,
    never blocks it; the trace's `sec` line writes the writer's time that second and its worst tick's, what it hasn't
    written (`spill_pending_kb`) and the appends refused past the cap (`spill_overflows`). That sizing is for the steady
    rate: after a long return the trim can append up to `TRIM_PER_TICK` entries a tick, about 1 MB [I], so a disk held
    through such a catch-up could fill the cap in about a second and break the spill for the session, where the
    synchronous spill blocked the tick instead (@fable-reviewer; rare, it needs a backlog past 64 MiB). Known residual:
    reads of written runs stay on the simulation thread (a late re-run's, in drive, or a range answer's), so a cold
    segment's read can still stall a tick; `disk_read_ms` names it, and it is no fault of the writer. A write that fails
    on the writer breaks the spill as a failed write here did: the frames trimmed after it were already pruned from the
    chain log and aren't held, the same loss as every earlier frame of a broken spill, and reads and `entries_held`
    answer `None` for them. The deferred store's calls stay on the simulation thread: it writes only in a flood.
  - *What the log is kept for* (M3 A8 1f; `node/log_keep.rs`). Once a second a node drops every whole segment below the
    lowest frame anything may still read or be asked for, the lowest of:
    1. the present less `merge_window_s` and 60 s: an image may be that old when it is chosen, and is pulled and
       imported before the entries above it are asked for;
    2. the replica's tail (`keep_from`), and what is still read below it (`rerun_reads_from`, S2 v1.38): a history job reads
       up from a fetched image below the tail, and after a long absence the records still to be told final are read a few a
       tick while the tail has jumped ahead. The tail alone would let their log go;
    3. each present member's horizon here. A silent member stays present, so its whole absence stays, with no limit (the
       user's rule), until it is back, leaves or is kicked;
    4. per present member and other author's chain, the first entry the member may lack: the one past its receipt (its
       `Progress`), or the chain's first if it never named it (one started while it was away, say). This is the one-way
       fault: this member hears it, so h moves on, while it lacks everything since. It lacks nothing stamped up to its
       admission, or up to the newest frame the two signed one entry set for less 60 s; so an author that stopped below
       a member's base, which `Progress` never names, holds nothing. The signatures alone wouldn't do, since it signs up
       to its present whether or not it holds the entries. Nor does a re-base of this member's: a world it takes says
       nothing about what the others lack, so what was known of each before it still counts (`Node::keep_through`);
    5. a frame the caller pinned (`Node::pin_log`; none by default).

    A need the log no longer reaches is left out by itself; the member's others still count. Only what is still read (item 2)
    keeps all that is left then, since it names the lowest of several reads. A re-base brings the log's
    cover down to the base again, so what relinks there is placed, and holds it until the replica says what its re-run
    reads.

    A receipt, and a frame signed alike, never go back, so after a member re-bases backwards (a history
    fetch) they claim too much, and the others may let go of entries it still has to fetch when its base is older than
    item 1. So whoever serves an image pins the frame of the newest one it gave the asker (item 5) until the asker is in
    step again, at a frame past the serve, or no longer present, or until the drive is at the free space at which an absence
    goes (M3 A8, 1c-4; `Agreement::pin_log`, pe-app's `keep_log_for_served`).

    In step that is about 11 min of log, some 48 MB at 2 players [I, from 4.4 MB a minute measured]; an absence adds
    about 114 MB per player-hour [I]. The index grows with it, about 5 MB an hour [I].

    *The floor.* At 5 GiB free on the log's drive the oldest absence goes, whole and at once, and then the next: part of
    one is of no use, since a re-run needs every frame from its base and a returner every seq from where it stopped. The
    log is one run of frames, so only the oldest frees anything. That puts this member's own work that nobody has
    received last, since it starts no earlier than any absence; when it would go next, the player is told at 6 GiB free,
    and in any case a minute before. What a re-run there still reads is waited for, and the pin holds, down to 2.5 GiB
    free; below that nothing does, with or without an absence, since a full drive would cost the whole log. The tail
    alone holds nothing at the floor: while a member is away it stands at the settled frame, about where the absence
    starts. An absence that went stays gone, its later part included, until the member lacks nothing from before. A
    member whose absence went takes another machine's image when it is back (`AgreeEvent::BelowBase`, the history
    fetch). The writer thread reads the free space as each segment starts and again after an absence goes (`Fs::free`),
    so no tick waits for it. While it can't be read, the log has a cap of 1 GiB instead and its oldest segments go past
    it, which can end an absence too; the player is told then as well.

    What the player is told comes from `Agreement::log_notes` (S3 v1.31; app.md 4), and the trace's `sec` line carries
    `spill_mb` and `spill_free_gb`. Rows: `node_tests/log_floor.rs`.
  - *A trim per tick* (v0.1.3, the on-time ticks after a long return). A trim moves at most `TRIM_PER_TICK` (5,000)
    final entries out of memory a tick; the rest goes on the next ticks (`tick` resumes it). Until then `kept_from`
    never passes a frame still wholly in memory, so every read is served as before, from memory or the log, and
    `kept_from` reaches the value an unbounded trim gives. A 5-minute backlog made final at once trimmed 46,694 entries
    over 16,975 frames in one call: 68-69 ms with the log on disk, 50-52 ms of it the appends [V, one run]. The range
    index's prune (`prune_by_seq`) isn't bounded: it drops every final row stamped below `kept_from` when it moves,
    about 8 ms for those 46,694 rows [V], linear in the backlog. Rows (node_tests/staged.rs): a trim bounded to one
    entry a tick reads as an unbounded member's, also across an epoch switch.
  - *A miss* (`AgreeStats::spill_misses`): `entries_spilled` below `kept_from` with nothing to give: below what
    the log is kept for, a failed disk, or no log. Only that read counts, since it is a late entry's re-run (`entries_of_set` below
    `kept_from` doesn't). The replica then fails the job and repairs from the other members; pe-app tells the player
    "A late action reached further back than this machine still keeps, so this game may need to re-sync with the
    other players.", at most once a minute.
  - *`final_entries(from, to)`* is by height (@fable-reviewer on 67e61e31b): every entry a final cut in
    `(from, to]` made final, at its stamp, which may lie below `from`'s frame. Ranges that chain hold each final entry
    exactly once. `None` if the range isn't kept whole: `from` below `kept_from`, or a cut in it made final an entry
    stamped below `kept_from`. A caller that needs a base (the merge, the fault bundle) applies the replica's
    valid-base rule: `from`'s state is a base only if no entry in the range is stamped below `from`'s frame;
    otherwise it needs an older base, or the merge is refused. That is a function of the final log, so every member
    decides it alike; which of the two is the merge owner's call.
  - *Known limit, until P2-8's replica side* (@fable-reviewer's M1 on 67e61e31b; a release rule: no user kit is cut
    from a main with P2-1 and without P2-8). An entry that arrives stamped below `kept_from` is final, but no member
    serves it from memory: `entries_at` answers `None` there; the entry log on disk serves it, and the replica reading
    it there (a re-run from a base below the late entry's frame) is P2-8's replica side (@diverge-eng). Before
    P2-1 it was void as `Late`, alike everywhere. It happens at n >= 3 when a member is dark for longer than `keep_s`
    while it keeps playing, then returns (with the silence tally off it is no longer removed at 30 s).
    `pe-app`'s test of it pins what the replica then does. Each such frame is reported as a change once, on
    arrival: a cut that makes a served entry final, or voids one never served, changes nothing below `kept_from`.
  - *Known limit, until P2-2 and P2-3:* deferral can still drop overflow, and the leader's waits (section 3) still
    end; an entry they delay is now late-but-applied, a re-run rather than a void.
  - Tests (`node_tests/stamps.rs`): a late author applied at its stamps everywhere; an entry stamped below the final
    frame accepted at `submit` and served at once; a dark member's backlog after repeated unfilled waits (three 6 s
    blackouts at n = 3; its 20 % loss version is P2-3's) final at its stamps with no void; a late arrival served at
    its stamp and reported below the final frame; an older final cut's log, and `final_entries` by height; the
    horizon, from the first frame before any chain; a joiner's entry stamped one frame below E void as
    `BeforeAdmission` and never served at any member, and its next, at E's frame, final there.

## 6. Mutations (feature `mutants`, never in production state)

`NoSignatureCheck` (one of the model's controls), plus `RateLimitRemoved` and `HorizonRuleOff`, which the model does
not cover (`crate::mutants`). Each is inert unless the node's configuration names it, and each has a control row
that fails under it. (M2 F6) The vote's defects went with the vote: `VoteWithoutChainValidation`,
`AcceptProposalUnchecked`, `QuorumOneTooSmall`, `NoLockRule`, `NoTimeouts`, `VoteWithoutRoot`, `NoAbstention`,
`NoBacklogCap`, `NoProgressCap` and the rest, with their controls.

## 7. Where pe-agree differs from the model

**The v0.1.4 record too** (section 3): the model is of the vote, which went with M2 F6.

- Votes go to every member as signed messages on the Protocol lane, so each member forms certificates itself (n is
  small; this is n^2 votes per view). Riding them in acks is a later wire saving.
- **The leader from the proposal's own chain, with a bounded history.** As the model does (committed_in), a
  member derives the leader of a proposal's view from the chain its parent certifies, so members at different
  committed heights agree on it. pe-agree keeps every stored block's reputation state, and the headers of the last
  256 committed blocks after their bodies are pruned. A voter that has committed further than a proposal certifies
  can still derive its leader. Past that history it refuses, which costs that view a timeout, never safety:
  certificates, not leaders, decide finality.
- **What the leader check doesn't stop** (@design-reviewer): a voter takes the first proposal of the
  view, by proposer key, whose own parent names its proposer. Under the timeout-certificate path a Byzantine member
  can propose on a different eligible parent whose chain names it as leader. Voters that hold it vote for it, the
  others for the honest proposal, and the view times out [I]. That costs at most one view, like a Byzantine leader's
  silence, and never safety.
- **Blocks travel by name once certified.** A proposal whose parent this member lacks waits (one per view) while
  the parent is fetched by name from every member; a final block's missing ancestors are fetched the same way
  before any of them is reported final. The model delivers every proposal to every member.
- **The adaptive timeout** (crates/pe-agree/src/core.rs): the cadence, plus the largest of a floor, three times the
  measured time from entering a view to its certificate, and twice the measured wait from entering a view to its
  proposal (both averages weighted 1/8 to the newest), growing by half after each timeout certificate, up to a
  ceiling; the count of growths halves at each commit (section 3). The proposal wait is sampled once per view, only
  from the view's rightful leader's proposal that passed the core's checks, clamped at this member's current timeout
  (so a leader can raise others' timeouts no faster than by proposing late), and also when the proposal comes after
  this member timed out in the view; a view this member led and saw certified decays it by 7/8, so a member that
  leads every view (the reputation rule at n = 2) doesn't keep a slow link's estimate after the link recovers
  (measured: timeouts back under 1 s within 2 s of a drop from 1.2 s to 50 ms). The first sample sets the estimate
  directly (ruling): a slow first view is real information, and the per-view clamp bounds it. All
  three limits are durations. A view
  ended at once (a root split, an abstention, more than n - q timeouts held) or a leader's view its backlog cap kept
  empty doesn't grow it, so the timeout grows only at a member whose own timer fired: at n = 2, where the members
  alternate, it grows about every second timed-out view (@design-reviewer's L2).
- **Empty cuts don't pause yet.** v0 proposes on every cadence, empty or not; the pause after the last content cut
  becomes final (section 3, "The last cut needs a child") comes with an idle mode in which nobody times out.
- Blocks are named by hash; the model names them by their path of views and cuts.
- Roots are real state hashes; the model's root is one bit (right, or wrong on one fault-injected replica).
- The model has one or two entries per author and two or three content cuts; its bounds and what is exhaustive are in
  `models/cuts/README.md`.

## 8. Membership change: epochs (model v1)

**Epochs went with the vote** (M2 F6). A membership entry takes effect at its own stamp, and a member's table is the fold
of those entries (`pe_seams::membership`). What this section says of epochs, the reconfiguring cut E, suffix cuts, quorums
and epoch certificates is the v0.1.4 record.

**Still in force:**

| Rule | What it does now |
|---|---|
| A `Leave` is its author's last entry | `submit` refuses anything after it (`SubmitError::AfterLeave`). It names the ends of the chains its author closed (`leave_ends`), and is linked only once those are here |
| Whoever is no member acts on nothing | An entry counts only if its author is a member at its place in the frame's order (`Membership::is_member_at_place`). What was signed before the membership's opening (the last `Admit` or `Return`) belongs to an earlier one |
| Only an admin lets in or takes out | An `Admit`, a kick, a `Return` or another's departure by somebody else is a forged claim, and takes its author out |
| When the leaver may quit (`leave_settled`) | Once every other member's `Progress` names the `Leave`, or after 5 s (app.md 4) |

Ruled by the coordinator (epochs, as DiemBFT v4 reconfigures), with @design-reviewer's gaps and wording. Built in pe-agree for `Leave`, `Admit`, an admin's `Remove` and the
automatic removal of a silent member (below); `Rechain` is not built yet.

- **Build order: `Leave` first** (coordinator; @item:primordial-engine/m1-leave-a-member-leaves-gracefully-and-the-rest).
  M1's demo has a member leave and the other carry on alone, and at n = 2 that is impossible without epochs: q = 2,
  so once the leaver is gone nothing becomes final again. pe-agree builds the epoch machinery (the epoch in
  messages, the reconfiguring cut, suffix cuts, the switch at E's finality) with `Leave` only; `Admit`, `Remove`
  and `Rechain` follow on the same machinery. The persisted vote state below comes with `Rechain`, the only change
  a restarted member makes. At n = 1, `quorum(1)` = 1, so the remaining member certifies alone and finality is the
  usual two-chain (model v1's leave-2to1). The world side is pe-world's, from the same final `Leave` entry, as
  `World::admit` applies a join: it removes the leaver's two hands, releases its claims and drops its permissions
  at the leave's stamp (@world-model).
- **In pe-agree** (crates/pe-agree/src/node.rs, `Leave` only):
  - A `Leave` is a class Protocol entry whose payload is `pe_agree::LEAVE`. The `Leave` rules run over each cut's
    newly effective entries in the final log's order, the same in `finalize` and in the roots' `effective_in`: a
    member's first `Leave` takes effect, and a later entry of its key is void as `AfterLeave`.
  - E is the first block above the final cut whose effective entries include a `Leave`. Past it, the leader proposes
    only suffix cuts and a voter refuses anything else (`Reject::AfterReconfig`); a suffix cut is never reported
    final (`CutFinal`), so the epoch's final log ends at E.
  - When E is final, the node starts the next epoch's core: E's cut is its genesis (heights go on from E's), its
    members are the old ones less the leavers, and q follows. Each epoch signs under its own domain (the line in
    epoch 0, so its signatures are unchanged, then a hash of the line and the epoch), and its core messages travel in
    an epoch envelope (`Wire::Epoch`); a message of an epoch the node isn't in is dropped without a fault.
  - The old core is kept 30 s after the switch: it times out, proposes suffix cuts and votes them with E's root, so a
    member that missed E's finality finishes it. Past that, such a member fetches the epoch certificate (below).
  - Cuts advance only members' chains: a former member's chain keeps its head, and a cut that advances it is refused
    (`Reject::NotMember`). Its stray entries and messages are dropped without a fault.
  - *What a leaver signed past E* (v0.1.3). A member that took such an entry in before it switched (a member that had
    switched refuses it) served it pending; no cut will ever judge it. At the switch it leaves the prediction, as at a
    member that switched first, and so does its chain's predicted head, so this member's vote and timeout heads claim
    nothing a switched member can hold; the frame reports as changed. Each such entry is void as `AfterLeave` at E,
    only where it was held: members' voids may differ there, their final logs and served frames don't. A non-member's
    chain is never predicted again (a later cut still lists it at its head). Its pending count, and any fetch of its
    entries, go with it. Row (node_tests/remove.rs): the removes row with one member's links 100 ms slower.
  - `submit` refuses anything after the member's own `Leave` (`SubmitError::AfterLeave`).
  - **A `Leave` that would empty the epoch is void as `LastMember`** (@design-reviewer's L1 on e3597563): the line
    keeps its last member, which stays a member and may sign again. With several in one cut, the earlier ones in the
    final log's order take effect.
  - **When the leaver may quit** (@design-reviewer's M2, coordinator). E's finality is local: at n = 2
    whoever forms the certificate on E's suffix child has E final first, and if that is the leaver and it quits then,
    losing what it hadn't sent, the other stays in the old epoch with q = 2, stuck as after a crash (measured: 3 of 9
    runs). So each remaining member, once E is final there, tells every leaver so (`Wire::EpochFinal`, unsigned: a
    forged one can only make a leaver quit early), every second while its old core is kept, and S3's
    `leave_settled()` is true once every remaining member has. pe-app waits for it before quitting, with a visible
    bound ("leaving…"; @engine-architect). Measured: waiting for it strands no one in the same 9 runs, quitting
    355-558 ms after the `Leave`.
  - **A member that missed E fetches the epoch certificate** (@design-reviewer's M3; coordinator; @item:primordial-engine/pe-agree-a-member-that-missed-its-epoch-s-reconf). Once the others' old
    cores are gone, nothing finishes E for a member still in epoch e. So a member in e that receives a core message
    of a later epoch from a member of e asks that member for the certificate that ended e (`Wire::FetchEpochCert`): at
    once, then after 1 s, doubling up to 8 s, while it is still in e. It keeps the message (the latest 64) and replays
    it once it reaches that epoch.
    - The answer (`Wire::EpochCert`) is the certificate a joiner starts from: E's proposal and its certified suffix,
      oldest first, and the top's certificate. The member checks it against e's members
      (`epoch::verify_certificate`: every certificate a quorum of e's members signing under e's domain, the blocks
      chaining, every block above E a suffix cut, and a two-chain). It then takes the proposals into its core as
      fetched blocks (`Core::adopt`). The two-chain rule commits E there, the ancestors of E it lacks come by block
      fetch, and E's entries by entry fetch, as for any final cut.
    - **Its switch is its own**, from E's changes: unlike a joiner, it trusts nothing from the sender, not even the
      next epoch's members. A certificate that fails is a `Protocol` fault from its sender; one for another epoch is
      dropped. A member that missed several epochs fetches one certificate per epoch, the next from a member of the
      epoch it has reached.
    - **What a member keeps for it.** For each of the last 8 epochs it ended, the certificate and the proposals of the
      committed blocks its core still kept at E (by bytes, section 4's ranged catch-up), within one 64 MB budget with
      the current core's: the ended epochs' are dropped oldest first. It serves the certificate at most every 0.5 s per
      requester and epoch, a block per block fetch, and ranged asks (section 4), in that epoch's envelope.
    - **Limits.** A member behind E by more than the bodies kept, or more than 8 epochs behind, can't catch up this
      way: it is told so (`CannotCatchUp`) when every other member says `NotKept`, a known limit until F5. The ask goes only to
      a member of the asker's own epoch, so a member that missed the epoch admitting a key still sees that key as a
      non-member (below, at a joiner). A leaver that missed E's finality past the old cores' 30 s never learns it, since
      nobody sends it a later epoch's traffic: it quits at pe-app's leave bound, harmless to the line, since its
      `Leave` is final (@design-reviewer's nit on 5d532552).
    - **Re-fetch.** A block fetch is sent once per block, so one lost on a link that has just come back would leave the
      gap below E open. Each certificate taken in re-sends the fetch of the first block below E the member lacks
      (walking down through the blocks it holds whose parent it lacks), so the gap heals at the ask's back-off
      (@design-reviewer's Low 1 on 5d532552). Ordinary catch-up re-sends a lost block fetch too (section 4, "A lost block
      fetch is asked again").
    - The consensus hash is v8: no new setting, but two new messages, a wire change, so builds before and after
      refuse each other at start.
    - So leaves at n >= 3 are supported (they weren't before this, coordinator). Tests
      (node_tests.rs): 3 -> 2 with a remaining member cut off from the `Leave` until 10 s after the old cores are
      gone, which reaches epoch 1 and finalizes with the other; 4 -> 3 -> 2 with one member cut off through both
      changes, which fetches two certificates; a forged vote, a forged proposal, a certificate with no two-chain
      refused, and another epoch's dropped.
  - **A cut's identity is its `CutRef`** (S3 v1.7; L2): heights go on across the switch, so the old epoch's suffix
    cuts and the new epoch's first cuts share heights with different frames.
  - The consensus hash is v5: this build's final log differs from v4's from the first `Leave`.
  - v6 adds no setting: votes and timeouts carry the lateness reports of section 3 (stamp-ahead), a wire change, so
    builds before and after refuse each other at start.
  - Tests (crates/pe-agree/src/node_tests.rs): 2 -> 1 (the leaver stays for E, then quits; the other finalizes
    alone), 3 -> 2, an entry signed after the `Leave` void as `AfterLeave` at the same cut everywhere, the leaver
    waiting for `leave_settled` (and the naive quit as its control), the last member's `Leave` void.
- **The table of roles** (guest rights; pe-seams table.rs `GovTable`): the membership fold, the world and a joiner's base
  hold one table, and one function, `GovTable::step`, says what an entry does to it at its place. pe-replica's world acts
  on the same verdict, so the two can't differ. It holds:
  - **the members**, each with their role by its id, rights an admin switched for them alone, if any, and the frame their
    membership opened at;
  - **the roles** (at most 16), in an order: Admin first, with every right and out of reach, Guest always there, and any an
    admin makes. The order alone says which is the higher; rights are never compared. Changed rights count at once for
    whoever has the role;
  - **the matrix**: the role for a confidant of an admin, a friend of one or somebody they invited, a friend of another
    player, and a stranger. A changed cell counts for whoever comes in or is reported afterwards. The domain
    says at its genesis what they start as (`NodeConfig::genesis_table`; app.md 4);
  - **a row for each player of whom something is kept**, here or not: the role an admin chose for them, whether they are
    kept out, whether that is kept with the domain, and `named`, that they held `ADMIN` or `ADMIT` here before. At most 256:
    a row with nothing but `named`, of a player who isn't here, makes way for a new one; if there is none, a new choice
    does nothing, and a removal takes its player out without keeping them out (`Note::NotKeptOut`).
- **What changes it**, beside `Admit`, `Leave`, `Remove` and `Return`, each a Protocol entry of its own kind:
  - **`SetStanding`**, by an admin: a player's chosen role, whether they are kept out, whether that is saved. What it
    doesn't name stays. It does nothing if no admin would be left, or if it would keep its author out.
  - **A report** (`GovReport`) by any member's game, of what another member is to its own player: confidant or friend. By an
    admin it counts for the first or second row, by anybody else for the third. It raises the role to that row's if that is
    the higher, and never lowers one or touches a chosen one.
  - **`SetMatrix`**, by an admin: a cell, or a role's rights, place or name, a new role, or one taken away that nothing uses; or how
    long the domain stays open while no admin is reached (5 s to an hour, 30 s at first [U]; app.md 4.1h).
- **An `Admit`** says what the newcomer is to its author and can name a role. A role counts only from an admin and is then
  the chosen one. Otherwise the role chosen before counts, else the matrix'. Nobody can let in a player who is kept out. A
  member with `ADMIT` and without `ADMIN` lets in by the third row.
- **A newcomer whose table is wrong** ends with the others'. The table is hashed with the world, so it shows at the first
  comparison of signed frames, and a player who is alone with it takes the others' world; agreement starts again from the table
  in there. With only one other player there is nobody else to ask, and that one's table counts (divergence.md 4.5c)
  [V: `a_player_told_a_wrong_table_of_roles_ends_with_the_others_table`].
- **Who is a forger:** a claim over another member (`Admit`, `Return`, a kick, another's departure, `SetStanding`) by a member
  without the right for it does nothing. Its author goes as well, unless they are `named`, or the claim carries the entry
  that gave them the right (`gov::with_proof`). That entry is of this line, stamped no later than the claim, by somebody else
  who is `named` in the table there or whose entry carries a proof in turn, four at most. A proof makes its bearer `named`.
  pe-agree attaches it to every own claim whose author wasn't `named` where its fold starts, however long ago the right was
  settled, and keeps it when its fold starts anew from a later world: somebody who was cut off then can still come back with an entry that makes it void
  [V: `a_right_that_was_settled_is_proven_still_when_somebody_comes_back`, `a_right_is_proven_still_after_a_newer_world`]. It checks its signatures with the entry's own, so fold and world need no keys. So an honest player who couldn't know that their admin had been removed
  stays, and everybody finds the same from the table and the entry alone.
- **A `Return`** (M3 A8, 1i; pe-seams membership.rs, gov.rs `Return`): a member's game closed without a `Leave`, and its new
  game asked to join. A Protocol entry naming the key is written by an admin's game; for a player with neither `ADMIN` nor
  `ADMIT` also by a member with `ADMIT`; and by any member with the player's own signed request (`BackRequest`), so that the
  only admin can come back through a guest. The request names the line, the new game's tag, the member it asks, the frame
  at which the membership it ends opened, and the last frame at which it counts. It counts only for that member, and only if the membership there opened at or
  before that frame and the frame is earlier than the `Return`'s own, which is none past the last: each opens the membership later, so none counts
  twice. Who passes one on is never a forger for it. A membership ends by the key's own wish to come back, never by silence. At its place the membership closes and opens again, with the role the table holds
  there, so no machine ever has one half without the other. It does nothing for a key that is no member there (kicked or
  gone before it) and when it names its author; without the right or a request it is a claim as any other. In the table
  only the frame changes at which the membership opened. `Membership::takes_effect` and `Membership::opening` show it. The world does what a leave
  does, then what an `Admit` does, at the same place (pe-replica `come_back`): the old hands and claims go, two new hands
  come, and a Private domain's list is untouched.
  - The member's chains from before stay in the log and count as a departed author's: h isn't held by them, no promise
    of the new game's covers them, and its signature pairs start afresh.
  - `AgreeEvent::Returned` tells it, with `undone` when a late kick of its author takes the effect away. The same event
    tells of another member that left, or was removed, and was let in again by an `Admit`, all while this one was
    away: it learns of both at one step, so for it that member was one before and after, and only the new game's link is
    right from then on. It isn't told where the opening moves on because the first of two `Admit`s turned out void: that is
    the same game (`Node::let_in_again`). Nor is a member told that was itself let in after that, in a world from before
    it: it never met the old game. Nor is a member of itself: "came back" means there that another game took its
    place. The new game knows its own return (`Node::came_back`) and judges it in its own fold, also when its start lay
    above it.
- **In pe-agree, `Admit`** (coordinator; shape, after
  @fable-reviewer):
  - **The entry.** A class Protocol entry whose payload is pe-seams' `gov::Admit`: a tag (`pe.agree.admit/`, delimited so no other tag starts with it), a format
    version, the admitted key, what the player is to the author, the role an admin names, if any, a `request` (to be signed
    by the joiner, naming line and epoch) and `vouches`. The last two are empty.
  - **The decision is a pure fold**, `GovTable::step`: no world state, no callback into the app. It runs in the
    membership rules beside `Leave`'s, in the final log's order, on final and certified ancestry alike, so every member
    makes the same `Admit`s effective. An `Admit` takes effect if its author is a member and the fold admits it; else it
    is void as `NotAuthorized` (a malformed `Admit` too). One whose key is a member, or admitted earlier in the epoch,
    is void as `NoChange`. (S3 v1.20) The admitted key's entries stamped below E's frame are void as
    `BeforeAdmission` (section 5, "No entry is late"). S2 applies an effective `Admit`'s world side: pe-replica calls `World::admit` with the role
    the payload names, at the entry's frame, so the world at E holds the joiner's member row, role and hands (its
    `Admit` arm beside the `Leave` arm; @coordinator-opus). Where the hands stand is provisional until
    @world-model's spawn rule (app.md 4, "Joining from a cut").
  - **M1's rule is one row** (an interim; the user's join-rule matrix replaces the fold's rule and data, not the
    protocol): vouched by an admin, admit, with the signer's own signature as the vouch. An admin chooses the role,
    ADMIN included (the user: any admin can add another admin).
  - **`GovState` is per epoch:** every member's role bits, one table like the world's member table. It starts from
    the genesis record's member roles (`NodeConfig::genesis_gov`, carried by the record like the members, not in the
    consensus hash) and changes only at an epoch switch, by the `Admit`s (with
    their roles) and `Leave`s its E made effective. So a line whose opener left can still admit (tested: A admits B as
    an admin, A leaves, B admits C).
  - **E is the first cut with any effective change**, a `Leave` or an `Admit`; the next epoch's members are the old
    ones less the leavers plus the admitted keys. `LastMember` counts the admits made effective before the `Leave`.
  - **The joiner's start** (crates/pe-agree/src/epoch.rs). When E is final at a member, it records the next epoch's
    start (`Node::epoch_start`): the epoch certificate (E and its certified descendants up to the first block whose
    parent is in the very previous view, the shortest such chain, each with a quorum certificate of it; built upward
    from E, so a member whose core went far past E before it switched still has one), the next epoch's members and `GovState`, the head entries E names
    and each chain's highest final stamp. The inviter's app sends it to the joiner after E is final (app.md 4, `JoinStart`); the joiner starts with
    `Node::join`, which checks the certificate against the epoch its invite pins: every certificate has a quorum of
    that epoch's members signing under its domain, the blocks chain, every block above E is a suffix cut, and some
    block's child was proposed in the very next view (the two-chain rule), so E is final. The joiner then starts in
    epoch e + 1 with E as its genesis. E's certificate's root is the world's root at E (`Node::start_root`), which the
    joiner's import must match.
  - **Trusted from the inviter, not proven by the certificate** (as the world import at E is in M1): the next epoch's
    members and `GovState`, and the chains' highest final stamps (head entries are checked against the heads E names).
    Deriving them needs E's entries, which a member that missed E fetches (above) but a joiner doesn't hold. Once S2 writes `Admit`s and `Leave`s
    into the world, the joiner can instead check the members and roles against the world it imports at E, whose root
    E's certificate covers (@engine-architect). The invite pins the epoch by `core::members_hash(line, epoch, members)`.
  - **Limits.** One epoch only: an invite must pin the epoch that ended at E (a joiner of an older invite would need
    the chain of certificates and each epoch's entries, not built for joiners). At n >= 3, a member that hasn't
    switched yet sees a joiner's first messages and entries as a non-member's (a `NotMember` fault, dropped; the
    entries come back by fetch) until it reaches the joiner's epoch, by the fetch above if it missed E for longer.
  - **An admitted joiner that never starts halts the line** (@design-reviewer's Medium on b84295a2). Once the `Admit`
    is final, epoch e + 1 counts the joiner, and at M1's 1 -> 2, q = 2 needs its vote: if it never runs e + 1 (a lost
    welcome, an import that doesn't match `start_root`, a crash, a build mismatch found only after the `Admit`), the
    other member never finalizes again, and can't leave either (its `Leave` needs the joiner's vote; `Remove` isn't
    built). It is the crash at n = 2 below, reached by any failed join. So pe-app writes the `Admit` only once the
    joiner has shown it can start (its hello received, consensus hash and build matched, live on the link), and shows
    the stuck state ("waiting for B to join…") if e + 1 never certifies (@engine-architect). A timed undo comes with
    `Remove`.
  - **A `Leave` in the same E as an `Admit`** (Low 1): the joiner tells each member that left at E that it has
    started from E (`Wire::EpochFinal`, every second for 30 s, as a remaining member does), and `leave_settled`
    waits for every member of the new epoch, the joiner included. So a leaver never quits before the member it hands
    the line to has started (tested: A alone admits B and leaves in one cut).
  - `Node::join` sorts and dedupes the pinned members before checking (Low 2).
  - The consensus hash is v7: the final log differs from v6's from the first `Admit`.
  - Tests (node_tests.rs): 1 -> 2 (M1: A alone admits B, both finalize, B's root at E certified), the admin chain
    through a leave, an `Admit` and a `Leave` in one cut, `NotAuthorized` and `NoChange`, a start refused for another epoch, a forged vote, a truncated
    certificate and a key not admitted.
- **A crash at n = 2 is not a leave.** A member that vanishes can't be removed at n = 2 (`Remove` needs its own
  vote), so the other stays unable to finalize; only a graceful quit, which lingers about a round trip for E's
  suffix, ends in an epoch of one. **An interrupted leave ends the same way** (@design-reviewer's L2): if the
  leaver's process exits after E's proposal but before E is final, or the remaining member is unreachable when it
  quits, the remaining member is stuck as after a crash, and worse, since inclusion has paused since E's proposal.
  So pe-app's quit waits for E to be final, with a visible bound ("leaving…"), and says what the remaining member
  shows if it never comes (app.md, @engine-architect).

- **Epochs.** A line's members are fixed within an epoch; epoch 0's are the genesis members. A membership change
  ends the epoch at a final cut, and the next epoch starts from that cut with the changed members. Proposals, votes,
  timeouts and their certificates name their epoch, and a message of another epoch counts for nothing in this one
  (control c). The quorum, the rotation and the views are the epoch's own; views restart at 1.
- **Membership entries** are ordinary signed entries (class Protocol), validated in chain order like any other:
  - `Admit{key}`, by a member: the key becomes a member.
  - `Leave`, by the leaver. **It is the last entry of the leaver's chain** (coordinator, from
    @world-chunks's answer): pe-agree refuses to sign anything after it on any chain of that key
    (a local `SubmitError`), and an entry of that key in epoch e that comes after its `Leave` in the final log's
    order, on any chain, is void as `AfterLeave` (@design-reviewer's L1: a key may have two chains in an epoch, and
    a returning member's new chain is in a later epoch), so hand entries stamped after the leave can't enter E. A
    void, not a fault (@design-reviewer): verdicts stay per cut, and the key stops being a member at E
    anyway. Both names are S3 changes, to confirm
    with @engine-architect when the seam's version is bumped.
  - `Remove{key}`, by an authorized member other than the one removed, so a crashed, departed or Byzantine member
    can be removed. **Built for an admin (S3 v1.13, M2 S3,
    @item:primordial-engine/m2-s1-s3-agreement-at-3-8-players-open-internet-h):** the payload is pe-seams'
    `Remove { key, reason }` (tag `pe.agree.remove/`, version 1, the key, a reason byte). The governance fold allows
    `RemoveReason::Admin` by an admin of the epoch for a key other than its own (pe-seams' `GovTable::judge`), and denies the
    rest: a non-admin, its own key (that is a `Leave`) and a malformed payload. (`RemoveReason::Silent` and
    `Departed` are the silence rule's, next.) The rules run beside the
    `Leave` rules in the final log's order: void as `NotAuthorized` if denied or the author isn't a member, `NoChange`
    if the key isn't a member or has left or been removed earlier in the epoch, `LastMember` if it would leave no
    member. Otherwise the key departs as a leaver does, from the `Remove`'s place: its later entries are void as
    `AfterLeave`, and the next epoch starts without it, t and q recomputed. Its world side is the leave's: pe-replica
    calls `World::leave` for the key at the `Remove`'s stamp (its hands, body, claims and permissions go). A crashed
    member's vote isn't needed: at n >= 3 the rest are a quorum while at most n - q are down (removing two down at
    n = 7 in one cut, the five carry on at once). At n = 2 a crashed member still can't be removed (its vote is part
    of q = 2). Tests: pe-agree node_tests/remove.rs, pe-replica tests/peworld.rs. The consensus hash is v11. Who is authorized, for `Admit` too, is governance's (admins, the user's ruling); in the model it
    is abstract, and the Byzantine member runs both authorized (it may sign `Remove{honest}` and `Admit{sybil}`) and
    not (@design-reviewer, Low 4).
  - **Not responding (S3 v1.20; @api-eng's note, reviewed by @world-chunks and @fable-reviewer).** `Agreement::not_heard`
    gives, per other member of the epoch, the frames since this member last heard it *acting*, and the bound past which
    pe-app tells its player "<player> isn't responding" (app.md 4). Acting is an entry of k's (the clock moves to its
    own stamp, never past the present, so old entries arriving late show when k last acted, not now), a vote or
    timeout of k's for this member's current view or the one before, or a non-voter's advancing `Progress`. That is
    stricter than *hearing k* below, whose window is 4 views. The bound is 5 s, or twice the current view's timeout if
    that is longer, since a healthy member that isn't leading and sends no input signs about one timeout per view;
    with head announcements (v0.1.3 part 2) it becomes 5 s. `joining` lists the members admitted that this member
    hasn't heard acting since their admission: a joiner signs nothing until it has started, fetched the cut's state
    and simulated to the present, so pe-app gives it `T_join` first. A key admitted again counts from that admission,
    not from what it did in an earlier membership; and it is reported `Joined`, never as its leave or kick undone, which
    is said only when the closing lost its effect (v0.2.1). It is local, reads only, and is in no vote. pe-app sets
    `silence_s` to infinity, so the tally below removes nobody: a silent machine is never dropped (the user, 11-29,
    Q2 b), and its players are told instead. M2's F6 removes votes and timeouts, and must keep this read alive on
    head announcements.
  - **Silent members (S3 v1.14; the user's 30 s rule; @world-chunks's silence-removal design, rev 4 approved by
    @design-reviewer; the coordinator's rulings).** Off in pe-app since v0.1.3 (`silence_s` infinite; above).
    A member silent for `silence_s` (30 s, a world setting in the consensus hash) is removed at a cut and may rejoin.
    Silence is local, so no one member's word removes anyone:
    - *Hearing k* is new signed content by k reaching this member by any route: a chain entry above the highest seq
      held on that chain, or a vote or timeout of k for a view within 4 of this member's. The clock runs on stamps (an
      entry's stamp; the present for a current vote), so replays and drip-fed old entries reset nothing.
    - *The vote:* a member that has heard nothing new from k for `silence_s` signs `Remove{k, Silent}` (reason 1),
      offered by S3's `take_protocol` and signed by the driver; once per `silence_s` per k and epoch once signed (an
      offer the driver didn't sign comes again a second later). Proposals don't move the clock: a live leader also
      votes. None at n <= 2,
      where quorum(n) needs k's own vote.
    - *The tally* (pe-agree's `Tally`, folded from the final log alone): a vote by a member about another member
      counts unless k is departing already or the vote is stamped at or before k's newest final entry in the epoch (k
      was alive at that frame) or below its first cut (void as `NoChange`). Each final entry of k drops the counted
      votes stamped at or before it, and k's
      entries in a cut count before the votes in it. The vote that brings the distinct voters to quorum(n) (n the
      epoch's members, k included) takes k out as an admin's `Remove` does, from its place. A vote about itself is
      `NotAuthorized`. q honest-or-not signers include at least t + 1 honest members that heard nothing of k.
    - *The world follows by an explicit entry* (coordinator's (b)): the vote is nothing in the world. Once the epoch
      drops k by the tally, every member signs `Remove{k, Departed}` (reason 2), offered every second while k awaits
      departure, so a member admitted or restarted after the drop offers it too. It is effective only while k *awaits departure* (removed by the tally, no `Departed{k}` effective
      since): `NotAuthorized` for a current member, `NoChange` otherwise (a duplicate). pe-replica applies the
      effective one as k's leave at its stamp; a `Departed` on a key with no world row is a true no-op. Until it
      applies, about a round trip, k's silent hands stay, frozen.
    - *Rejoin:* an `Admit` of a key awaiting departure is void as `NoChange` (coordinator), so k comes
      back fresh, after its leave. The awaiting set carries over epochs and is in `EpochStart` (start record v2), so
      a joiner decides the same. pe-app's inviter holds its `Admit` back while the key awaits departure (S3
      `awaiting_departure`), saying "… is rejoining…", so that, stamped after the departure is final, it follows it.
    - *A non-voter (S3 v1.17; the coordinator's ruling on case 1, after @design-reviewer's M2 on Part 1).* In
      package mode a non-voter signs no chain entries and no votes, so the clock above would remove it after
      `silence_s` even with its links alive, and its `M` would then be refused `NotAuthorized`. The user's rule is
      no automatic removal for a slow or lost connection, only after total silence. So:
      - *Voter side:* a `Progress` from k, a non-voter, whose stepped frame advances, received on k's own link
        (Progress is never relayed), also counts as hearing k. An honest voter signs no `Remove{k, Silent}` while it
        hears k so; once that stops, `silence_s` applies as for anyone.
      - *Tally side:* k's final entries can't make votes against it stale, so a vote against a non-voter counts only
        while it is stamped within `silence_s` (in frames) of the newest counted vote against k; older ones drop.
        Votes from separate link blips, each toward one voter and more than `silence_s` apart, never add up to q
        (blips within `silence_s` of each other do, as ruled). A truly silent k still goes: each
        voter signs about `silence_s` after it last heard k, so their votes land within a few seconds of each other,
        and a voter whose vote dropped signs again `silence_s` later. Consensus hash v14 (with the packages).
    - *What it can't tell apart:* a member that receives but can't send is silent to the others and is removed after
      `silence_s`; it still receives, so it sees itself out. One that sends but can't receive is heard, and is never
      removed automatically (admin-only, as a slow or one-way link is).
    - Consensus hash v12. Tests: pe-agree node_tests/silence.rs (a crash at 4 after 30 s; two down at 7; 3 -> 2; never
      at 2; votes before a return; receive-only and send-only links; a removed member's late entries after the drop; a
      replay of old entries; the voids; the early rejoin and its retry), pe-replica tests/peworld.rs.
  - **Non-voters (S3 v1.16; S7 row 4a Part 1; the coordinator's ruling A).** A member can stay a member without
    voting: a slow member at n >= 3 that the merge path stops counting, or B on L' after a `Branch` (row 4a Part 4).
    The epoch's voters are its members less `non_voters` (`NodeConfig`, start record v3).
    - *What a non-voter is:* a member like any other for entries. Its entries are cut, judged and become final, it
      receives every cut and certificate, and its driver roots and compares them. But q, t, the proposer rotation,
      timeouts, the reputation window, the progress watermark and the silence tally count voters only. A non-voter's
      core never votes, times out, proposes or reports (`Core::voting`), and a voter refuses a vote or timeout of a
      non-voter as `NotMember`.
    - *`Voter{k, votes}`* (pe-seams `Voter`, tag `pe.agree.voter/`) changes k's vote at the next epoch, through a
      final cut like any change. A promotion (`votes`) is k's own only: another member's promotion of k would turn
      k's crash into a voter fault, so one faulty voter promoting a hung non-voter could stall the session within t
      (@design-reviewer's H1 on Part 1). k signing it is the evidence that k is alive; pe-app's dwell decides when
      k asks. A demotion follows `voter_rule`, a
      world setting in the consensus hash (v13). Its default, `SelfOrTally`: k's own `Voter{k, false}` takes effect
      at once, and otherwise the voters' demotions of k count in the epoch's tally. The one that brings it to q of
      the epoch's voters, none of them k, takes effect (@design-reviewer's M1: q of the old voters, the same count as
      any of the epoch's certificates). Each demotion vote is stamped, like a silence vote: one stamped at or below
      k's newest final entry is void (`NoChange`), and a counted one drops once k has a final entry stamped at or
      after it, so votes from a lag k has since caught up from never add up to q (M1 on Part 1). Stamps follow the
      frame clock, not k's simulation frontier, so a k that is slow but still sending entries keeps making the
      voters' demotions stale: the tally demotes only a k that has stopped being heard (a hung one), and a slow but
      live k is demoted only by itself. Such a k that never demotes itself is one voter fault, within t
      (@design-reviewer's note on Part 1). `SelfOnly` and `AnyVoter` exist for tests and controls.
    - *Voids:* `NotAuthorized` for a promotion of another member, a non-voter's demotion, or another voter's
      demotion where the rule allows none.
      `NoChange` if k isn't a member, is leaving, already votes as asked, or this epoch's end already changes its
      vote: a second valid demotion is a no-op, not a refusal. `LastMember` for a change (a demotion, a `Leave`, a
      `Remove` or a silence removal) that would leave the next epoch with no voter.
    - *The threshold:* 60 s behind the faster frontier (F3's trigger) is judged in pe-app and pe-diverge, never
      here. Consensus checks only who signed. k normally signs its own demotion. The voters sign a few seconds
      past 60 s, so a hung k is still demoted.
    - *Safety* holds while faulty voters are at most t(voters). A demotion can lower t, as a `Leave` can: 4 voters
      becoming 3 takes t from 1 to 0 (@design-reviewer's L3).
    - Tests: pe-agree node_tests/voters.rs (a self-demotion at 4, then two down go on, with a control that stalls;
      n = 2 with a lone voter; a self-promotion counted again; the tally's q; a non-voter's demotion and a voter's
      promotion of another, both void; one faulty voter and a hung non-voter at 5 don't stall; the last voter; the
      rules); node.rs tally_tests (a demotion goes stale once k is heard after it); codec's start record v3.
  - **Assumption: governance never authorizes a Byzantine member.** The authorized run breaks agreement, as
    expected (model v1's remove-auth-byz): removing an honest member at n = 4 leaves n = 3 with t = 0 and the
    Byzantine member still in. Agreement holds only while every key that may sign `Admit` or `Remove` is honest
    (@design-reviewer).
  - `Rechain{epoch, old head}`: seq 1 of a restarted member's new chain under the same key (below).

  A change takes effect only through a final cut, never at inclusion (control a). Several changes in one cut apply
  in the final log's order; one that changes nothing (admitting a member, removing a non-member) is void.
- **The reconfiguring cut E** is the first cut of a chain in epoch e that includes an effective change. Every
  descendant of E in epoch e is a **suffix cut**: E's frame and E's heads, nothing new. Voters refuse any other
  descendant (`Reject::AfterReconfig`; control b). Suffix cuts are exempt from `FrameNotAbove`; E is on the grid, so
  they are too. They exist only so that E can become final under the two-chain rule. Whichever certificate finalizes
  E or a suffix cut above it, epoch e's final log ends exactly at E (control e), so no epoch has two final
  reconfiguring cuts. After a view change during the suffix, the next leader proposes an empty child of the highest
  certified block (E or a suffix cut) under the usual lock.
- **Epoch e+1 starts** at a member when E is final there. Its genesis is E, its members are e's with E's changes
  applied, and t and q are recomputed. A leaver keeps voting in e until E is final; at n = 2 the suffix always needs
  its vote, so a graceful quit lingers about a round trip (@fable-reviewer, via). The epoch
  certificate is E's proof of finality: E, the suffix up to the block finalized with it, and the quorum certificate
  of that block's child in the next view. A member that missed it fetches it like a committed block (section 4).
- **Entries across the change.** Only inclusion pauses, from E's proposal until E is final (about one round trip).
  Members whose chains continue keep authoring, and their replicas keep predicting; what they make meanwhile goes
  into e+1's first cut. That cut's parent is E, so "late" is measured against E's frame by the ordinary rule
  (section 3, pe-agree's own predicate). Changes that arrive during the suffix wait for e+1 and are judged against
  e+1's members.
  - **Expected voids:** a leaver's or removed member's entries that E doesn't cover (their author isn't a member of
    e+1), and a restarted member's old-chain entries above E's heads.
  - **Property:** no entry of a member that stays a member across the change, on a chain that continues, is void
    because of the change.
- **A joiner** admitted at E imports the world at E through `World::admit` (the M1 interim's path; E's root covers
  the admission). Its invite pins an epoch: the epoch's id and a hash of its members, signed by the inviter. The
  joiner verifies each epoch certificate from there to E, against the members each epoch had. Its chain starts at
  seq 1 with entries stamped at or above E's frame (lower is late). Admits pending together go into one E, so a burst
  of joins (ten at once, say) takes one epoch, not ten.
  - **Open test:** a joiner entering a frame clock that is already running. Epochs don't change it, and nothing
    tests it yet (@fable-reviewer).
- **Return** is a `Leave` (or a `Remove`), then later an `Admit`; the returning member starts a new chain.
- **Restart in place (`Rechain`).** A member whose process restarted has lost its chain's head. Its new chain under
  the same key starts with `Rechain{epoch, old head}` (the head it can fetch from peers, if any). Naming the epoch
  and the old head is its replay protection outside the chain: an old `Rechain` can't restart the key again in a
  later epoch (@fable-reviewer). It is the one extra chain a key may have in an epoch; two chains under one key are
  otherwise as in section 2. The restarted member signs nothing else until its `Rechain` is final: its authoring
  pauses, unlike a continuing member's. At E the old chain closes at E's heads, and its entries above them are void.
  The new chain's later entries are stamped at or above E's frame: the per-key stamp floor across chains (section 2;
  control d). The `Rechain` entry itself is included in E, so it is stamped below E's frame, possibly below old-chain
  entries E includes; it has no world effect and is exempt from the floor (Low 3).
  - **A second restart before the `Rechain` is final** loses the new chain too. The member fetches its `Rechain`
    (seq 1) from peers and continues that chain. If no peer has it, the earlier `Rechain` was never included, so a
    fresh one is still the only extra chain, and allowed (Low 2).
  - **Votes after a restart** (coordinator; @design-reviewer's Medium). A restarted
    member that forgot which views it voted in could vote twice in one view: an equivocation by an honest key. One
    that kept its views but forgot its `high_qc` could time out with an older one, so a timeout certificate's
    `high_view` falls below a committed block and the lock rule lets a fork through. So the vote state is safety
    data: the epoch, the highest view voted in, the highest view timed out, and `high_qc` (the certificate itself,
    since timeouts carry it), written before each vote or timeout is sent. Those two moments suffice: the lock's
    proof uses only members that voted for the committing child. A restarted member votes and times out only above
    the stored (epoch, view), compared lexicographically since views restart in each epoch; one that missed epoch
    changes fetches their certificates first. (Not voting in epoch e at all would make a restart impossible at
    n = 2, where q = 2.) It is a requirement on the node: pe-app keeps it in the same per-machine data folder as
    `identity.seed`. The model checks two forgetting variants as control f.
- **Out of scope:** at n = 2 an absent member can't be removed, since q = 2 needs its vote. That case is the user's
  branch rule.
- **Model v1** (models/cuts) checks sizes 2→3, 2→1, 3→2, 3→4 and 4→3, and a restart, with one Byzantine member at n = 4
  (the removed one). Properties: agreement across epochs; the same members per epoch; no epoch with two final
  reconfiguring cuts; the property above on continuing chains; a burst of joins takes one epoch. Controls, each of
  which must give a counterexample:
  - (a) a change takes effect at inclusion;
  - (b) voters accept a descendant of E with new entries;
  - (c) a vote counted in another epoch, a removed member's included;
  - (d) the `Rechain` stamp floor broken (old-chain entries accepted above E's heads, or the new chain's below E's
    frame);
  - (e) the epoch's final log ends at the cut that finalized E, not at E;
  - (f1) a restart that forgets the views it voted and timed out in; (f2) one that keeps them but forgets its
    `high_qc` (n = 4 with the Byzantine member).

## 8a. Packages and the merge entry (S3 v1.15; M2 S7, seam only)

The seam a cut-off member's package and its merge entry `M` use (pe-seams `package`; divergence.md 9, package delta
r2 Fix 1, model v2's layer 2). This version defines the types and the event. pe-agree's rules for them (the store,
the fetch by name, inclusion once q voters hold the package, the vote gate and the verdicts at `M`'s final cut) come
with S7 row 4a's Part 2 (@ticket:primordial-engine/s7-row-4a-pe-agree-pe-seams-the-merge-back-seams).

- **Intents** (`PackageIntent`, signed under `pe.sig.package.intent.v1`): B's actions while cut off, numbered by
  their place in the segment. They are never chain entries: no cut includes one, and they execute only through `M`.
- **The commitment** (`Commitment`, signed under `pe.sig.package.commitment.v1`): the segment (B, the line, the base
  cut, a generation number, the predecessor package), B's ordinary chain head at the seal, the intents' count, their
  highest stamp `top`, and a hash over them. The package's id is the hash of the commitment's bytes. It doesn't cover
  the signature, so a commitment signed again after a crash keeps its id (@design-reviewer's L1).
- **`M`** is a Protocol entry by the segment's author whose payload (`MergePayload`, tag `pe.agree.merge/`) is the
  signed commitment itself (@design-reviewer's H1): every member, a non-voter or a later joiner included, decides
  `M` from the final log and the entry alone. Only applying it needs the intents, fetched by the package's id from
  any holder and checked against the commitment (`verify_package`).
- **The verdicts** (`MergeOutcome`): `Accepted`; `AlreadyMerged`, a retry; or `Refused` with `MBelowIntents` (`M`
  stamped at or below `top`), `SecondPackage`, `PredecessorNotMerged` (the id and segment stay free),
  `NotAuthorized`, `BaseNotKept` (the base isn't a final cut of this line members keep history from) or
  `HistoryBudget` (the final log from the base to `M` is over the protocol's byte budget, the coordinator's ruling C).
- **The event** `AgreeEvent::Merged { entry, package, segment, final_frame, outcome }`. `final_frame` is `F_M`.
- **The landing frame `A`** [R 11-28, @coordinator-opus]: the frame of the first final cut, in final order, whose
  heads give one `(M, X, root)` `q` distinct electorate signers. Each `Ready{M, X, root}` is a Protocol entry in its
  signer's own chain, by a member that computed the merge pair to the grid cut `X` (the first final cut at or above
  each multiple of `R_ready` frames, default 1 s), with `root` the merged copy's root there (divergence.md 9.2).
  The electorate is frozen at the epoch in which `M` became final, `A` also needs enough current voters holding the
  matched state to form the current quorum, and the merge fails as `ElectorateGone` or `RootsDiffer` (on 3
  consecutive grid cuts) [R 11-28]. What voids a `Ready` and the rest are in 8a.3 (S7 row 4a-2,
  @ticket:primordial-engine/s7-row-4a-2-pe-agree-ready-m-x-root-entries-plac). `D` is only an estimate shown to the
  admins and the returner (divergence.md 9.3a), and the order of application is pe-diverge's and pe-app's.
- **`Agreement::package(id)`** returns a held package, verified, or `None`.

### 8a.1 pe-agree's rules (S3 v1.17; row 4a Part 2; consensus v14, start v4)

- **The store** (pe-agree `packages`). A package is held only once `verify_package` passed, whoever served it: the
  intents are exactly the ones the commitment names, all signed by the segment's author, a member (rules 1 and 8),
  and all of class `Input` or `Edit`: governance and agreement's own entries stay out of the gameplay carry (r2
  Q1(b); @design-reviewer's M1 on Part 0). An empty package (no intents) is allowed: it only uses up B's segment.
  At most two per author (a package and its predecessor), each at most 16 MiB of intents [I]. Past two, the
  author's oldest generation goes, but never one that a pending `M`, or an `M` accepted within the window, names:
  if each of the author's packages is so needed, the new one is refused as `OfferError::Busy` (@design-reviewer's
  H1 on Parts 2-3: otherwise an author could push two empty packages after its `M` was accepted and evict it from
  every holder, and the members still fetching it could never apply the merge). B stores its own with
  `Agreement::offer_package`. A pending `M`'s package that is neither held nor being fetched is fetched again.
- **The fetch.** `Wire::FetchPackage { id, from }` asks for the intents from `from` on; `Wire::Package { p, from,
  intents }` answers with the signed commitment and at most 256 intents, within the asker's serve budget. Chunks
  arrive in order, and a chunk is taken only from the holder the fetch last asked, or from the author (M2: a member
  racing junk chunks into another's fetch would otherwise restart it for good). Each intent is checked as it
  arrives: its segment, its `seq` in order, its class and the author's signature. A bad one drops the partial at
  once, and the fetch moves to the next holder. The intents' hash is flat, so a server that sends B's real intents in
  the wrong set shows only once the package is complete; that partial is then dropped the same way. The fetch starts before `M` exists: after
  `offer_package`, B pushes the first chunk, unasked, to every voter that doesn't hint it holds the package, again
  each second until q voters hold it. A voter takes an unasked first chunk only from the author itself, a member,
  with a commitment that verifies, and while that author has fewer than 2 packages wanted there. A newer
  generation's push replaces the author's older unasked ones, and an unasked fetch that no `M` names lapses after
  60 s [I] (L1: a B that crashed mid-push and offers anew isn't refused for good). The voter then asks for the
  rest. An `M` arriving in the log also starts the fetch (rule 7's pre-fetch), from its author first,
  then from the members that hint they hold it.
- **Holder hints** (the coordinator's ruling B). `Progress` carries `holds`, at most 8 ids of packages the sender
  holds. They are unsigned and link-authenticated, as the rest of `Progress` is. They are kept for any member, but
  count only while that member votes.
- **`M` is offered, not submitted** (found by the first test run: a waiting `M` went late). Like any entry, `M` is
  void as late once a final cut's parent frame passes its stamp. An `M` that waited at a leader until q voters held
  its package was therefore void, with no verdict. So S3 offers `M` through `take_protocol`, as it offers silence
  votes: once q voters hold the package (B's own view: itself plus holder hints), at most once a second, until an
  `M` of it is in the log. If that `M` goes void as late (a leader's hints lagged B's, or a voter blipped), it is
  offered again, until a verdict names the package (M1); a second `M` that is final is `AlreadyMerged`, a no-op. The driver signs what it is offered, and pe-app never submits `M` by hand. `M` is then
  stamped at the present, above the intents' `top`, and goes into the next cut.
- **Inclusion** (rule 7, amendment 1). A leader's cut stops each chain before a pending `M` until q voters (the
  leader included) are known to hold its package. Only that chain waits. It's a guard: an offered `M` doesn't wait.
  An `M` signed by hand before q voters hold its package waits (before S3 v1.20, once a cut passed its stamp it was
  void as late, with no verdict; since v1.20 it waits until it expires, and is then refused). An `M` that is past
  the merge window from its base no longer waits (L2). **Expiry is judged at the cut's frame** (S3 v1.20): `M` is
  expired for a cut whose frame is more than the window past its base, which is exactly when `BaseNotKept` refuses
  it at that cut, never by the present. Judged by the present, a cut lagging it could include `M` with no holder
  quorum and accept it (found when v1.20 stopped voiding a delayed `M`).
- **The vote gate** (rule 7; L5). A voter offers no root for a candidate that includes an `M` unexpired at the
  candidate's frame whose package it doesn't hold (`wants_roots` withholds the cut). So a final cut that can accept
  `M` means q voters hold its package, and a silent B blocks nothing (rule 8).
- **Checkpoints and the running byte count** (the coordinator's ruling (e), with @fable-reviewer's fixes). Every
  member counts the effective final entries' bytes, each entry as its payload plus 200, through each final cut. A
  final cut is a checkpoint when it is the first final cut in its 1 s bucket of frames (frame / rate), and so are
  genesis and every reconfiguring cut. Each checkpoint is kept with its frame and its running count, for the merge
  window (`merge_window_s`, a world setting fixed at genesis, 600 s by default). A joiner takes the window's rows,
  the running count at E and the accepted packages from its start record (start v4), unchecked, as it takes the
  members (epoch.rs).
- **The verdicts**, at `M`'s final cut, in the final log's order, by every member alike. A malformed merge payload is
  void as `NotAuthorized`. A well-formed `M` stays effective whatever its verdict, which is the first of:
  1. `Refused(NotAuthorized)`: `M`'s author isn't the segment's, the commitment's head names another author, `M`'s
     author isn't a member, or the commitment's signature doesn't verify against the segment's author (the id
     doesn't cover the signature, so a badly signed commitment has the good one's id);
  2. `AlreadyMerged`: the same package was accepted within the window (a retry; a no-op);
  3. `Refused(MBelowIntents)`: `M` is stamped at or below the commitment's `top`;
  4. `Refused(SecondPackage)`: another package was accepted for the segment;
  5. `Refused(PredecessorNotMerged)`: the commitment names a predecessor not accepted at or below this cut;
  6. `Refused(BaseNotKept)`: age first: the segment's line or base isn't this line's, the base is above `F_M`, or
     `F_M` is more than the window past the base. Then the base must be a kept checkpoint, at the height and frame
     it names. A final cut that isn't a checkpoint is refused, by old members and joiners alike;
  7. `Refused(HistoryBudget)`: the running count at `M`'s cut less the base's is over `history_budget_bytes` (512
     MiB by default [I], above 8 members at 255 entries a second over the window plus the checkpoint's 1 s of
     rounding);
  8. else `Accepted`.
- **B's base** is therefore its newest verified checkpoint before the trigger: at most 1 s more replay than its last
  final cut.

### 8a.2 History pins (S3 v1.17; row 4a Part 3)

An accepted merge is applied from the final log between its base and `F_M` (`final_entries`, with each entry's
verdict: `Late` applies at its stamp, `BackStamped` and `Fork` never). So the members that apply it must still keep
that range, past the usual time cap (`keep_s`) and byte cap (`keep_bytes`).

- **Automatic.** While a member of the epoch doesn't vote, or a merge entry is pending, every member keeps the final
  log from the merge window's start (the final frame less `merge_window_s`): the oldest base a later `M` can name
  and still be accepted (@design-reviewer's M2).
- **The driver's pins.** `Agreement::pin_history(key, from)` keeps from `from` under a key of the driver's choice
  until `unpin_history(key)`, or until `from` falls out of the window. B pins its base from the trigger.
- **Over the cap** (the coordinator's ruling C): a pin holds past `keep_bytes`. Each trim it stops is counted
  (`Node::pinned_over_cap`, a count of trim passes, about one per tick (a tick that resumes a trim under way and then
  publishes a cut runs two), not of entries; not yet in `AgreeStats`, whose
  literals other crates spell out). The window, and so
  `history_budget_bytes`, bounds how much a pin keeps.
- **Held merges** (divergence.md 9.2, "A merge across an earlier landing"; the coordinator's go, 2026-11-28). A
  merge that becomes final while an earlier accepted merge's `S_A` is provisional is deferred, and its pass may run
  past the window. pe-app then calls `Agreement::hold_merge(package, base)` when it defers the pass, and
  `release_merge(package)` once its `S_A` is fixed. While held, the package is in the store's kept set, so it is
  never evicted (a third package from its author is refused as `Busy`, unless it is needed itself, which goes past
  the cap: @design-reviewer's M1), and the log is kept from `base` past the window. `hold_merge` returns whether it
  holds: `false` once the merge's record has left the window, and the merge layer then refuses the merge at once. A hold lapses at twice `merge_window_s` past the merge's final cut, counted (`Node::merges_lapsed`) and reported as
  `AgreeEvent::MergeLapsed` at the first final cut past it. The bound is in final-log frames from the merge's own
  final cut, so every member that held it lapses alike (the merge layer then refuses the merge, 9.2), and a hold is
  taken only while the merge's record is in the window. The merge layer decides by the event's `at`, the same at
  every member, never by when the event arrives (whichever trim pass first sees it). So a driver that never releases can't grow memory: per author, the packages its pending and in-window `M`s and held merges need (two beyond those), each at most 16 MiB, and the
  log from the oldest held base, reported over `keep_bytes` as pins are.
- A pin never restores what was already trimmed: `kept_from` says truthfully where the kept log starts.

### 8a.3 Where a merge lands (S3 v1.19; S7 row 4a-2; consensus v16, start v5)

An accepted merge lands at `A`, placed by `Ready{M, X, root}` entries (divergence.md 9.2; the coordinator's rulings of
2026-11-28 and 2026-11-29). pe-agree decides `A` and the two failures from the final log alone, at final cuts, so
every member reaches the same verdict at the same cut. pe-agree's `ready` module holds the rules. The models/cuts
`ready` row (`--ready`) is their reference model: the same verdicts, with every final cut a grid cut.

- **Grid cuts.** A final cut is a grid cut when it is the first final cut at or above a multiple of `R_ready`
  (`ready_every_s`, 1 s by default) in frames. Grid cuts are numbered `g` in final order. Each member keeps the
  newest `N + 2` (`N` = `ready_age`, 30 by default). Both settings are consensus-hashed. The frames are at the
  session's rate, which `FrameClock` fixes for the session in M1, so every member marks the same grid cuts; a node
  processes no final cut before its first `tick`, when it learns that rate (@chunks-reviewer's Low 1). A rate change
  within a session would have to move the grid at a final cut, and nothing does yet.
  `NodeConfig::validate` refuses `N × R_ready` at or above `keep_s` less 30 s (`READY_FETCH_MARGIN_S`, [I]), so a
  member catching up from a grid cut finds the final log from it still kept. pe-app checks it before starting a
  node.
  (**M2 F6 follow-up: removed, consensus v23.** `Ready` entries and the landing went with the vote (F6 step 5), so
  nothing read `ready_every_s` or `ready_age`. Both left `NodeConfig` and the consensus hash, with
  `READY_FETCH_MARGIN_S`, `NodeConfig::ready_every` and `ConfigError::ReadyAge`. This section is the v0.1.4 record.)
- **The entry.** `Ready` (`ReadyPayload`, tag `pe.agree.ready/`) is a class Protocol entry in its signer's own
  chain: the package's id, `X` (line, height, frame) and the pair's digest at `X`, opaque to pe-agree. The driver
  never signs one by hand. It gives its pair's digest at each grid cut it reaches (`Agreement::ready_root`), and
  pe-agree offers through `take_protocol` what the model's honest member signs: the newest grid cut it has a digest
  for (so a member keeps signing each new grid cut while the merge is pending), and each older one inside the age
  limit that another electorate member's counted `Ready` names (the co-sign). Each is offered once it is in the
  signer's own chain. A refused submit is offered again after 1 s, and a `Ready` gone late is offered again too.
  `Agreement::ready_reset` drops the digests after a repair, so a repaired member signs nothing until it has caught up
  again. A member started from a start record signs only grid cuts after the one current at its start, so that a
  key whose old chain may still carry a `Ready` in flight never signs that `X` again with another root and becomes an
  equivocator (@chunks-reviewer's Low 2). Today that covers every restart: a restarted process can't come back under
  its key in place (pe-app's `STILL_COUNTED`; `Rechain`, section 8, isn't built), only by a new invite, which starts
  it from a start record. `Rechain` must carry the same floor when it is built. `Agreement::landing` shows the open merge (its electorate, `q_E`, and the live grid cuts with the roots
  signed on each), so the driver knows where to keep digests and which `X` to catch up from.
- **The landing queue.** Accepted merges wait in final order, and only the head is open (two returners merge one
  after the other). Its electorate is frozen at `M`'s cut: the voters of the epoch in which `M` became final, with
  `q_E` = `quorum` of their count. The next merge opens at the head's verdict cut.
- **Counting**, in the final log's order at each final cut, before the cut's `M` verdicts. A `Ready` counts once a
  final cut includes it while `X` is inside the age limit (`g(cut) - g(X) <= N`). Signers count per key, never per
  chain. A well-formed `Ready` that counts stays effective; the others are void:
  - `NoChange`: its package isn't the open merge; its `X` is at or below the previous merge's verdict cut, or below
    the kept grid, or past the age limit; or it repeats one already counted;
  - `NotAuthorized`: malformed; its `X` isn't a grid cut of this line at or above `M`'s cut and below the including
    cut; its author is neither an electorate member nor a current voter; or its author equivocated. A second root by
    one key for one `X` is an equivocation: it is void, and none of that key's `Ready` for this merge count from then
    on, those already counted included.
  No new void reason: a void `Ready` changes nothing in the world, so pe-harness's kept-void rule needs no new arm.
- **The verdict at each final cut**, after the cut's `Merged` events, in this order:
  1. **`Landed`** (`AgreeEvent::Landed { package, x, root, cut }`, `A` = `cut.frame`): some `(X, root)` with `X`
     inside the age limit at this cut (`g(A) - g(X) <= N`) has `q_E` electorate signers, and its signers among the
     current voters reach the current quorum. If several do, the highest `X` lands (the coordinator's tie ruling).
     The age limit at the landing cut is the coordinator's ruling (2026-11-29, after @fable-reviewer; option (a)):
     without it, a later leave can complete an old `X`'s holders (models/cuts rd-n4), and a catch-up from that `X`
     would need history past `keep_s`. It needs signing at every grid cut, or an `X`
     that aged out would stall the merge.
  2. **`ElectorateGone`** (`AgreeEvent::MergeFailed`): no `X` inside the age limit, now or later, can reach `q_E`
     from its electorate signatures plus the present electorate members (those still members of the current epoch,
     equivocators left out). A grid cut still to come has no signatures, so this holds when the present electorate
     is below `q_E` and no live `X` reaches `q_E` with it. Once the live grid cuts age out the merge fails, and never
     hangs.
  3. **`RootsDiffer`**: at a grid cut, the grid cut that just aged out is differing if its leading root's electorate
     signers (counted inside the age limit) plus the present electorate members that signed nothing on it are below
     `q_E` (@fable-reviewer's rule,
     the coordinator's ruling: a silent or slow member never makes roots differ, it leaves the merge pending). Three differing grid cuts in a row fail the merge. The event lists those cuts and, for the last one,
     each root with its electorate signers, so an admin can see who differs from the returner (at `n <= 3`, the
     coordinator's ruling). A grid cut that isn't differing resets the run.

  There is no slowness deadline and no automatic retry (divergence.md 9.2). A merge a silent key blocks stays
  pending: `LandingView::waiting` names the keys it waits on (the present electorate members missing from the
  leading root while it is short of `q_E`, else the current voters missing from it), for the pending display. With
  `n` electorate members and `t` of them faulty and silent, that is outside the fault bound only when `q_E` honest
  ones aren't present (rd-n4: n = 4, one leave, one silent Byzantine key; accepted by the ruling).
- **Two-chain finality.** `Agreement::would_land(cut)` answers whether `cut`, a child of this member's final cut
  whose entries it holds, would place `A` if it became final next. It runs the final-cut path's rules for `Ready`
  (the chain verdicts, the membership rules, the landing rules) on copies. A voter asked to root a cut whose parent
  is only certified applies `S_A` once `would_land(parent)` says so (divergence.md 9.2, @design-reviewer's L1). It
  answers `None` while this member's finality lags the certified chain (entries missing).
- **Joiners** (start v5) take the grid, the landing queue with its counted signatures and the previous verdict's height
  from their start record, unchecked, as they take the merge window's rows. Own digests stay local.
- **Memory.** Per open merge, at most `N + 2` grid cuts, each with at most one signature per key (an equivocator's
  are dropped), so `O(N × n)`. Everything past the age limit is pruned at each cut.

## 9. Not in v0

One branch merging with the main line (model v2); quorum loss, unconfirmed play, the one-minute bound and split
groups (model v3).

- **Catching up from far behind.** Peers serve only their last 256 committed blocks. The chain log is pruned now
  (section 2, the trim), and entries below a chain's floor are served from the spill; past what the spill covers, a
  member behind needs the import path (@design-reviewer).
