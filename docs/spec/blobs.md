# Blob transport (W7)

Status: draft 2, 2026-11-27, by @api-eng (draft 1's review: @shader-reviewer, @engine-architect). Owner of this file and `crates/pe-blobs`: WS-api (W7,
@ticket:primordial-engine/blob-transport-the-bytes-of-names-and-meshes-ano). Rulings: @coordinator-opus (the design, Q1-Q4). Review: @shader-reviewer; pe-app's wiring also read by @engine-architect.

## 1. The problem, and what is already solved

A world names a blob by `BlobRef` (hash and length, world-model.md 3.4), and the store holding the bytes is per
machine. What already travels [V, main 5ef9b2c0]:
- **Inline-class blobs** (1 to 256 B, every name) inside the entry that introduces them, and in a joiner's import.
- **Carried simulation blobs** (257 B to 960 KiB, meshes and hulls) the same way (sim-blobs, 83b3052f).
- **A script's archive** inside its `CommitScript`, applied on every machine that steps the commit.

What doesn't, and this item fixes:
- **A display blob over 256 B** (a texture, a mesh to draw: `Appearance.material` today, a faithful visual mesh
  for .obj import later). Its entry carries only the reference, so the other members draw a stand-in for good.
- **What a joiner imports by reference only:** display blobs over 256 B made before the join, and every script
  archive (the import carries none, which is why M1 refuses a join into a world with scripts, app.md 4).

Not in scope (rulings Q1, Q3): simulation blobs stay capped at 960 KiB in M2 and stay in their entry, on the
ordered entry lane. Lifting the cap needs the vote hold and the late-entry rewind of world-model.md 3.4.

## 2. The design: pull by hash

Each machine runs one `pe_blobs::Fetcher` (sans-IO). pe-app gives it:
- every message on the **Bulk lane** (pe-net's lowest-priority lane: one stream per message, at most `L_bulk`, 64
  MiB, behind the delay guard; transport.md 3.2, 3.5, 4.3);
- each link's ups and downs;
- the references its world names, with `note(r, hint)`: those an applied edit writes (`refs::of_transaction`,
  `hint` its author), and every reference of the state after an import or at startup (`refs::of_snapshot`).

The fetcher keeps:
- **known:** every reference this world has named. A machine serves only these. A reference may be known and not wanted
  (`know`, not `note`): served if held, fetched only once something here notes it, as when this machine had no room for
  a shared file at first.
- **wanted:** the known references the store lacks. For each, the member it asked and when the answer is due, and
  the members that lacked it.

It asks the hint first (the author has the bytes), then the member with the fewest asks outstanding among those
whose links are up and that haven't lacked it. Each answer is checked on the way in (`BlobStore::put_checked`). The
store sits outside the hashed state, so the order bytes arrive in changes no root and no outcome.

Why pull, not push: a joiner and a member that was away need pull anyway, and pull costs one round trip more than
push. Push from the author may come later, once measured.

## 2a. Files: a manifest and its chunks

A file in the world (world-model.md 3.2, `File`, a clip's `Sound`, a `Playlist` and a material's maps) is a **manifest**, a blob naming its
**chunks**, each an ordinary blob (`pe_blobs::file`; @ticket:primordial-engine/in-world-file-sharing-with-files-shown-as-icons-i):

`"PEF1" ‖ length u64 little-endian ‖ each chunk's hash, 32 bytes`

A **picture's** may carry a preview, so that something of it shows before its file is here:

`"PEF2" ‖ length u64 ‖ the picture's width u32 ‖ its height u32 ‖ the preview's length u32 ‖ the preview ‖ each chunk's hash`

The preview is a PNG of at most 64 pixels a side and 1 to 16,384 bytes. Neither it nor the size is trusted: the picture's
own file decides, and nothing in the simulation reads either. Everything below holds for both forms.

- **Chunks are 1 MiB,** the last one shorter, so their lengths follow from the file's and a file has one manifest
  of each form and preview. Equal
  files are stored once, whatever their objects are called: the name is not in it.
- **A file of up to 7 MiB** has a manifest of at most 236 bytes, which travels in its entry (the inline class). A longer
  one's is fetched like any display blob, and so is one with a preview.
- **What is a manifest is decided by the field that names it,** `File.content`, `Sound.asset`,
  `Picture.content` or one of `Playlist.clips`, never by
  the bytes. So a chunk is never read as a manifest, and nothing nests.
- **Fetching** (`Fetcher::note_file`): the manifest is noted, and once it is here its chunks are, with the same author as the
  hint. One whose length doesn't match its number of chunks, or of a file over the limit, is counted
  (`Stats::bad_files`) and brings nothing more. The chunks meet the same caps as any blob.
- **The recheck** counts a named file's chunks as named, so they are neither retired nor refused to an asker while an
  object holds the file.
- **Saves and copies** (`pe_world::content`) hold a file's chunks with its manifest. A home whose file is still coming in
  saves without the bytes it lacks and says how many; its row names them still. Taking out or keeping a copy of such an
  object is refused until they are here, and a visitor who browses without joining can't take a file's object at all,
  since they couldn't fetch its chunks.
- **The limit** is 16 MiB a file for now, since the store is in memory and a save holds every byte.
- **What a file says about whoever took or made it** is taken out before it is stored (`pe_world::private`, called by
  `file::take_in`, which every file goes through that a player or an agent brings in). A phone writes the place, the time and
  the phone into a photograph, and everyone here gets the file.
  - **JPEG, PNG, WebP and GIF** are written anew from the parts needed to show them. The picture's own bytes are copied, not
    decoded. Which way up it is and its colour profile stay. A colour profile can name the screen or program it is of.
  - **HEIC and AVIF:** whatever isn't an item of the picture's is overwritten where it is, so that no other part moves. A
    small picture that is an item of its own stays, and could show what somebody has cut away from the large one.
  - **MP4, MOV, M4A and their kin** (`private::film`) are overwritten where they are, too. Such a file is made of boxes, and a
    player skips those it doesn't know: one that tells something becomes a `free` one of the same length, full of zeros. No
    other byte moves or changes, and the pictures and sounds aren't read.
    - *What goes:* places, dates, makers and models, comments, people, paths, purchases, and whatever isn't known. Also the
      tracks that are nothing to see, hear or read, with all their samples: action cameras keep the route there, others the
      time of day. So do subtitles that are a drone's route. And what lies among the pictures and is no track's, such as a scene
      that was cut away, unless a track of sound or a protected one doesn't say plainly what is its own.
    - *What stays:* title, artist, album, genre, number, cover (cleaned as a picture of its own), chapters, language and which way up
      it is.
    - **The whole file is looked through first.** One that isn't built as expected, or that is written in pieces and has such
      a track, stays as it is, and the player reads that.
    - What a camera writes into the pictures themselves isn't found.
  - **MKV and WebM** (`private::matroska`) likewise: what tells something becomes a `Void` of the same length, and the sums
    that some programs put in front of a part are worked out anew. When it was made, the programs' names, its file's name, other
    tags than a song's or a film's own, and attached files go; the tracks' names, subtitles' fonts and the cover stay.
  - **MP3** (`private::song`) likewise, in the lists before and behind the sound (ID3 and APE): lyrics, loudness and what
    players need to join two songs without a gap stay with the title and its like. Three rare lists behind the sound aren't looked
    for: Lyrics3, `TAG+` and an ID3v2 list at the very end.
  - **A picture that can't be followed** isn't taken in. TIFF, JPEG XL, JPEG 2000, Photoshop's and cameras' raw files stay as
    they are; the player reads after sharing one that it may still say it.
  - **Not looked into yet:** FLAC, Ogg, WAV, AVI, WMV, documents, 3D files, archives, and the file's name.
  - **Files from before** stay as they were, in worlds, saves and kept objects: another file would have another hash.

## 2b. Where a machine has only a part of the world

(Regions; world-model.md 3.5a.) What physics needs of a place comes along with it, and so do its small blobs. What is only drawn or heard
is fetched like any other blob, and three things differ from a world that everybody has whole:

- **A place that comes in names files that no edit told of.** So the present state is compared with the last one looked at every quarter of
  a second, whatever way something came in: walked to, from the domain's file, after a return, or in the world beside this one that
  the player is in. It costs the rows that differ, and nothing where nothing came. Each new name is asked first of whoever gave the place
  (`Fetcher::note_given`): they may be the only one who has it. Nothing is charged to them as an author.
- **What goes with its place isn't deleted.** Others who come there may have nobody else to ask. So a machine goes on serving what an
  object named that went with its place, if it has all bytes of it, and no longer fetches what it hasn't. An object is told from a deleted one
  by its mark (`World::find`).
- **It ends once the place is here again without the object:** then it was deleted or taken elsewhere meanwhile. What went out of a place that
  stayed, as when somebody threw it, is kept. 64 of those away are looked
  at each time. One that is known for longer is only given to somebody who names its hash.
- **The machine with the domain's file fetches what others' places name** (`47-storing-far-places.md`), though its own world never has
  them: as soon as such a place is written, first from whoever gave it. They wait with leaving until the place counts as stored, and
  that it does only with all its files. What comes after they are gone goes in with the next save. From then on this machine serves it too.

## 3. Messages (Bulk lane)

Each message is the format byte `1`, a kind byte and a body. It has one encoding: a list's count is implied by its
length, and a byte left over is a fault. A reference is 40 bytes: its hash, then its length as u64 little-endian.

| Kind | Body | Meaning |
|---|---|---|
| `1` Want | 1 to `max_want` references, none twice, none `NONE` | Send me these |
| `2` Have | a reference, then exactly its length in bytes | One blob's bytes |
| `3` Lack | a busy byte (0 or 1), then 1 or more references | I won't send these now. Busy: I hold them, but your budget is spent |

## 4. The rules

- **Serving:** a `Want` is answered with the bytes of each blob that is known here and held by the store, while
  the asker's budget lasts and all askers' together does (token buckets: `serve_rate` a second, up to `serve_burst`, and
  `serve_total_rate` and `serve_total_burst` for the machine; the answer that spends the last token may overshoot the
  burst by that one blob) and this tick's does (`tick_bytes`, below). An asker's rate is at most an even share of the
  machine's among those asking now (a `Want` within two `busy_retry`), so one that asks every tick can't take what the
  others wait for. The machine's rate, 67 Mbit/s, is more than many home uplinks carry: it bounds the work and what a
  changed client can draw, and doesn't keep an uplink free. pe-net's delay guard does, on each link by itself; whether
  that is enough for several askers on one slow uplink isn't measured. The rest it holds
  are answered busy; anything else is answered lack: not held, or not named by this world. The machine's store may
  hold another world's blobs, and naming the hash isn't enough to get them.
- **Asking:** at most `ask_blobs_per_peer` blobs, and `ask_bytes_per_peer` bytes, asked of one member and
  unanswered (one larger blob still goes, alone). An ask is due back within `ask_base` plus everything
  asked of that member and unanswered at `ask_rate`, at most `ask_max` (answers share the link, so a batch arrives near
  its end; a full batch at `ask_rate` fits; asks made later put it off, to at most twice `ask_max` in all). If it runs
  out, the next member is asked; an answer arriving later is still taken.
  An author serves what an edit of its own names from when it signs it, not only once its own machine has stepped that frame
  (pe-app's `BlobLoop::note_own`): the others may step it a moment sooner and ask at once, as over a home network, and a lack from
  everybody costs a `retry`.
  A lack moves the ask to the next member. While the author, or anyone else who hasn't lacked it, is full, a member
  whose lack is `retry` old is asked again: it may hold the blob by now. (One that sent wrong bytes, or let an ask run
  out, isn't asked again before the next round.) Members also ask from different places in the order of the hashes
  (each from its own key up). So several that want one file at once get a good share of it from each other, not all of
  it from its author. A busy answer waits `busy_retry`, then asks again, the same member
  included, since it holds the blob. The members asked are agreement's other members whose link is up (pe-net's
  `LinkState::Up`): a member admitted but not yet linked would drop the ask unsent.
- **Rounds, parking and retiring:** when every member whose link is up has lacked a blob, that is one round, and the
  fetcher waits `retry` and asks them all again. After `park_rounds` rounds the want is parked: it stays in the
  wanted set, unasked, until an entry or an import names the blob again (a `note`; the hold's `missing` doesn't
  re-arm it), or a new member's link comes up, which is asked once and the want parked again if it lacks it too.
  A round also makes the wanted set due a recheck (at most once a `retry`): pe-app holds
  the present state and the agreed one against those of the last recheck (`names::Names`, which keeps how many places
  name each blob), and each want neither names any more is retired (an
  overwritten field, a deleted object, a predicted edit rolled back), and each blob neither names is no longer served.
  The present alone would not do: it is speculative, and a prediction that overwrote a field, then dropped, would
  leave the old blob retired with nothing to note it again; an agreed name can't be rolled back, and a new name is in
  the present. This costs the rows that changed in between and what was noted since, not the world's size. After a
  repair or an import the present state is compared the same way, and only the names it brought are noted; the first
  view notes every name. Each of the two also has every parked want asked again. A note dropped at a cap (below) stays
  dropped until something names the blob again.
- **Caps:** a note is dropped and counted (`over`) when it would pass `max_wanted` wants, `max_wanted_per_author`
  wants named by one member's entries, `author_bytes` bytes one member's entries have made this machine want or
  fetch, or `machine_bytes` bytes for the whole machine. Fetched bytes stay charged, since the store keeps them (it
  has no eviction yet). Wants from an import or the hold have no author and meet only the machine's caps. A dropped
  note is noted again the next time an entry or import names the blob.
- **Work a tick:** pe-app's simulation thread serves and checks blobs inside its tick. Between two polls it serves at
  most `tick_bytes` (more is answered busy) and checks at most `tick_bytes` of arriving `Have`s (more wait for the
  next poll, and are counted `deferred`); one blob larger than that still goes, alone. Each blob waits once (a second
  `Have` for it is a duplicate), and at most twice `tick_bytes` waits: a `Have` past that is dropped and counted
  `over`, and its ask runs out and goes again. Serving copies a blob once,
  from the store into the message.
- **A link going down** frees its asks, and they go to another member at the next poll.
- **Faults** (the sender's, counted, never fatal, like every other lane's): a message that doesn't decode, a `Want`
  over `max_want`, a `Have` whose bytes don't hash to its reference (that member is then treated as lacking it), and
  a `Have` for a blob this machine neither wants nor holds. A `Have` for a blob already held is a late answer, and
  only counted.
- **Too large:** a reference longer than `max_blob` is never asked for, and is counted. It is 16 MiB less a
  `Have`'s 42-byte header for now, under world-model.md 3.4's 64 MiB, so that one blob's check or copy stays near a
  frame (measured below); pe-api writes no longer blob. Chunks, or the work off the simulation thread, come if a need
  appears.

The threat this bounds [I]: a modified client with EDIT names many hashes it doesn't hold, or many large blobs it
does. Its wants are capped at `max_wanted_per_author` and `author_bytes` on every other machine, parked after
`park_rounds` rounds, and retired once an edit removes them, so other members' blobs still arrive. Wants from an
import or the hold have no author: a joiner importing a world full of references nobody holds meets only the
machine's caps, and parking bounds the asks they cost.

Parameters [I, starting values to measure]:

| Name | Value |
|---|---|
| `max_want` | 64 |
| `max_blob` | 16 MiB − 42 B |
| `ask_blobs_per_peer` / `ask_bytes_per_peer` | 32 / 6 MiB |
| `ask_base` / `ask_rate` / `ask_max` | 5 s / 128 KiB/s / 60 s |
| `retry` / `park_rounds` / `busy_retry` | 10 s / 3 / 2 s |
| `serve_rate` / `serve_burst` | 8 MiB/s, or an even share of the machine's if less / 16 MiB, per asker |
| `serve_total_rate` / `serve_total_burst` | 8 MiB/s / 64 MiB, all askers together |
| `tick_bytes` | 8 MiB served, and 8 MiB checked, a tick |
| `max_wanted` / `max_wanted_per_author` | 65,536 / 8,192 |
| `author_bytes` / `machine_bytes` | 1 GiB / 4 GiB |

## 5. The hold-until-held seam (ruling Q2)

`Fetcher::missing(refs)` notes each reference and returns those the store still lacks. A caller that must not go
on without certain blobs calls it each tick until it returns nothing. The case it is for is a joiner that must
hold every script archive its imported state names (`snap.modules()` and `snap.pending()` sources) before it
builds and steps past the cut E. Lifting M1's refusal of joins into worlds with scripts, including building before
stepping, is @world-model's, under A1 (@ticket:primordial-engine/m2-a1-an-agent-writes-tests-and-commits-a-rust-t).
pe-blobs only supplies the bytes.

## 6. Display blobs on the way

Until a display blob's bytes arrive, its reader draws world-model.md 3.4's stand-in (a mesh as its bounding box).
`Fetcher::take_arrived` (`BlobLoop::take_arrived` in pe-app) lists what arrived, so pe-render can replace a stand-in.
Not yet: pe-api's query showing whether this machine holds a blob field's bytes, and pe-render's swap (no display
blob over 256 B is drawn from its bytes yet).

## 6a. Writing a blob (pe-api, api.md 5.3)

A blob field takes `null`, `{"bytes": "<base64>"}` (stored on this machine, at most 16 MiB less 42 B), or
`{"hash", "len"}` of a blob this machine's store holds. A machine names only blobs it holds, so the other members can
fetch them from it. A simulation blob over 256 B rides in the entry as a carried blob (pe-api's 768 KiB limit). A
display blob over 256 B stays in the store, and the others fetch it (@xr-eng's option (a) for .obj import).

## 7. Tests

[V `crates/pe-blobs/tests/fetch.rs`, in memory]: the author serves the bytes; a member that never named a blob
doesn't serve it; wrong bytes are a fault, and the next member is asked; unasked bytes are a fault, and a late
answer isn't; an ask that runs out goes to the next member; a link going down moves its asks; an asker over budget
is told busy and served later; the retry after every member lacked; a blob too long is never asked; a `Want` over
`max_want` is a fault; asks spread within each member's limit; the hold lasts until held; the members' set
replaces the links. Draft 2's: a want the world no longer names is retired at the recheck; a recheck comes at most
once a `retry` and stops serving what the world dropped; a blob every member lacked three rounds is parked, the
hold's check doesn't re-arm it, and a new member's link does; a re-armed blob the new member lacks too is parked
again after one ask; one author over its cap doesn't stop another author's blob; the bytes one author and the
machine may make it fetch are capped; a tick serves at most its budget, and one larger blob still goes alone; a tick
checks at most its budget of arriving bytes, and the rest wait for the next poll; an ask's wait is capped at
`ask_max`; a `Have` already waiting isn't queued twice, and at most twice a tick's budget waits. M3 A2's: a full
batch at `ask_rate` is waited for as a whole; an ask one member never answers runs out however much else it serves;
members that want one file serve each other (two and four receivers on 128 KiB/s uplinks); all askers share one
budget, and a greedy one leaves the others their share; a known blob is served, and fetched only once noted.
[V pe-app `blobs::tests::a_recheck_keeps_what_the_agreed_state_names_while_a_prediction_overwrote_it`]: A's next
edit overwrites an agreed material in its prediction, and a recheck between the two still serves the agreed blob.
[V release, `the_largest_blob_s_copy_and_check_take_about_a_frame`, 2026-11-27, on the dev PC while other agents
built]: for a 16 MiB blob, serving it (the copy into the `Have`) took 2.0 ms, and checking and storing it on arrival
took 15.3 ms: about one 16.7 ms frame. The test fails above 250 ms. On the laptop, about twice that [I, not
measured]: up to two frames for one largest blob.
[V pe-app `blobs::tests::a_display_blob_one_member_wrote_reaches_the_other_member_s_store`]: two members over the
in-process network; A's edit through pe-api's queue points `Appearance.material` at a 1 MiB blob, and B holds it two
frames later, with no fault on either side.
[V pe-app `net::tests::a_joiner_fetches_the_display_blobs_made_before_it_joined`, release only]: over real UDP on
loopback, a 300 KiB display blob A's final edit named before B joined reaches B after its import.
[V pe-api `edit::tests::a_blob_field_takes_its_bytes_or_the_hash_of_a_blob_this_machine_holds`, `base64_reads_one_…`].
