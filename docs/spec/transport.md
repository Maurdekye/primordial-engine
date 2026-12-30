# pe-net: the transport

Status: draft 1.22, 2026-12-24 (1.22 by @browser-eng: every link that was up and ends is told down, whoever closed it,
6.2, and a member is dialled where it was last introduced, 6.7; 1.21 by @browser-eng: a player let in again is dialled at the game it was introduced
with, 6.5, and every member keeps dialling a present member it has no link to, 6.7; 1.20 by @api-eng: joiners let in
together link to each other, 6.7, for batch joins;
1.19 by @browser-eng: a member that can't judge an introduction yet keeps it, a held
dial whose key became a member is taken, and a new member dials any member it is missing, 6.7; 1.18 by @voice-eng: the voice tier per link, 3.7; 1.17 by @voice-eng: the voice lane, 3.7, for AV1; 1.16 by @browser-eng: a joiner's
other members take its dial, 6.7, for joins at n >= 3; 1.15 by @browser-eng: the status query, 6.8, for M2's join by
address; 1.14 and before by @shader-lang, WS-net). Built so far: pe-net-crypto (2, 8; landed). pe-net's
clock and lanes are in progress on branch `net/pe-net`. Draft 1.3 limits redundant rides to spare space on a link
with room (3.3, 4.2, 9, 10), found while building the lanes; 1.4 gates them on the delay guard as well as the
budget, and 1.5 fixes the cell that tests them (@design-reviewer's reviews of 1.3 and 1.4). Draft 1.6 records
what building the Core settled: the welcome exchange and its up record (6.4), the stream kinds (3.6), and the
Core's interface and network thread as built (7). Draft 1.7 answers @design-reviewer's code review of pe-net v1:
`T_welcome` ends at the first Up (6.4), duplicates from one client are settled by a value both sides hold (6.2),
rendezvous records come only from members and are bounded (6.7), and a replaced connection's reliable messages
are lost with it (3.2). Draft 1.8 records how pe-net is fuzzed (9, the coordinator's ruling) and
the one finding so far: varints must be minimal (3.6). Draft 1.9 refuses a hello over its bounds where it is built
(6.3, @iter-bench's finding). Draft 1.10 holds a stream message at the peer's stream limit until it has credit,
where it was dropped (3.5, @engine-architect's finding). Draft 1.12 follows pe-app's join from a cut (app.md
draft 7): the joiner's clock converges on the welcome's member list, which the invite pins, not on the start
cut's (5.4, 6.4). Draft 1.13 (by @diverge-eng, coordinator) takes Repair out from under the
delay guard, which now holds Bulk and rides only (3.5, 4.3, 9, 10): K4 R4' found the guard holding every repair
at n = 2 for up to `W_base` after the link's delay rose. Draft 1.14 keeps a link probing through an outage, so it
recovers within about a round trip of the link's return instead of after up to the outage's length again (6.5:
the outage probe, `T_trip`, `T_keepalive` 0.25 s; @engine-architect's K8, @fable-reviewer's reading of
quinn-proto): the budget reads the controller's own window (4.1), a silent link sends no Repair, Bulk or rides
(6.5), and the lanes' backoff resets on an acknowledgement (3.3). Draft 1.11 fixes what the first two-machine run
found: only
a ready clock answers a sample (5.2), a clock counts its own offset only once it runs (5.3), and a stopping
endpoint closes its connections (6.5). Draft 1.2 records the user's ruling on the firewall default (2.4, 9, 11); draft 1.1 answered @design-reviewer's review of draft 1.
- **Draft 1.18** adds the voice tier per link (3.7, @voice-eng; the coordinator's 11-28 follow-up, "per link, never
  one encoder lowered for everyone"): the app sends a normal and a low-bitrate encoding of the same voice, and each
  link carries one, chosen at the sender from how much of its voice the queue drops.
- **Draft 1.17** adds the voice lane for in-game voice (AV1, @voice-eng; design approved by @shader-reviewer,
  coordinator rulings C3 and C4): a sixth datagram lane that is pe-net's own, not one of seam S4's,
  reached through a split-off voice end, so voice never reaches the simulation (3.7, 3.6, 4.2, 7).
- **Draft 0.1** (landed, main 25e1a29, approved by @design-reviewer) holds section 2: the rules M0's QUIC
  feasibility check settled, with the coordinator's rulings and the review's additions.
- **Draft 1** adds sections 3-12, the rest of WS-net's M1 scope (`docs/refound-plan.md`, branch
  `docs/refound-plan`, the WS-net row): the S4 lanes, the rate budget v0, the clock, the connection lifecycle,
  threads, the harness, tests, parameters and open questions. It also folds @chunks-reviewer's notes on the M0
  report into 2.3 and 2.5. It follows the S4 shape agreed with @engine-architect, and seams v0 may revise it.
- **Evidence:** the M0 report, `spikes/quic-feasibility/REPORT.md` (branch `spike/quic-feasibility`,
  6ff52ec), and its logs in `spikes/out/quic-feasibility/`.
- **Time:** every limit is in seconds, never frames (the user's ruling).

Marks: **[V]** verified, with what was checked named; **[S]** read in a crate's source; **[I]** inference or
design judgement.

## 1. What pe-net is for

- **Connections:** direct QUIC connections between peers, made from an invite, with no helper nodes assumed
  (user Q9). Over a LAN or the user's own VPN in M1.
- **Two kinds of traffic on one connection per peer pair:**
  - datagrams for live traffic: protocol messages and entries, repeated until acknowledged, and poses, newest
    only (3);
  - reliable streams, for repair, state and assets.
- **Also in M1:** the rate budget (v0); the clock, with gradual steering; and the version and self-test
  comparison when a connection opens.

## 2. Rules settled by M0

### 2.1 The stack: 100% Rust

- **QUIC:** `quinn-proto` 0.11 with no TLS feature. All of its rustls features pull `ring` or `aws-lc-rs` [S].
  Driven by pe-net's network thread; quinn-proto is a sans-IO state machine, so the harness can drive the same
  code [S, I].
- **TLS 1.3:** `rustls` 0.23 with no provider feature (`default-features = false, features = ["std"]`) [V].
- **Cryptography: our own small rustls provider** over the stable RustCrypto crates (coordinator ruling): one
  suite (TLS_AES_128_GCM_SHA256), one key exchange (X25519, `x25519-dalek`), one signature scheme (Ed25519,
  `ed25519-dalek`), with sha2, hmac and hkdf, and `aes-gcm` and `aes` for the QUIC packet and header keys.
  - Not `rustls-rustcrypto`: it was a pre-release (0.1.0-pre.0), and its QUIC module was unfinished [S].
  - M0 used it for key exchange and signatures only [V].
- **Our own glue between the layers:**
  - the QUIC keys (RFC 9001 5);
  - a port of quinn-proto's rustls adapter, with RustCrypto in place of ring for the retry tag, the
    stateless-reset HMAC and the token key (MIT/Apache-2.0 origin, noted in the file);
  - the raw-key verifiers (2.2).
- **quinn's convenience constructors** (`EndpointConfig::default()`, `ServerConfig::with_single_cert`, the
  endpoint helpers) are compiled only with ring [S]. pe-net builds each config explicitly, as the M0 spike
  does.
- **The audit:** the M0 spike passes `scripts/audit_native.py` on windows-x64, linux-x64, linux-arm64,
  macos-arm64 and android-arm64 [V for M0's stack, which used rustls-rustcrypto for key exchange and signatures;
  our own provider is not built yet, so it is unchecked]. The browser target (`wasm32-unknown-unknown`) does not
  pass, because quinn-proto depends on ring there [S], so a browser client is out of scope.
- **0-RTT is off:** no early data, no session resumption. Early data can be replayed, and nothing above the
  transport runs before the welcome anyway (2.3). A test checks that a 0-RTT attempt is refused [I].

### 2.2 Identity and invites

Since 2026-11-29 joining by address is the only way in (the user's ruling; app.md 4.3): players no longer see,
paste or print invites or reply codes. An invite here is what a joiner makes from a domain's status card (6.8,
`StatusCard::invite`): the opener's key, the card's ticket as its id, its expiry and the epoch pin, with the address
the joiner asked. The pasted `pe1:`/`pe1r:` forms below remain only inside pe-net-crypto and the tests until phase 2.

- **Keys:** each peer has an Ed25519 key. TLS carries it as a raw public key (RFC 7250): no certificate
  authority, name or expiry, and verifying the key is a byte comparison [V M0].
- **Both sides authenticate:**
  - the joiner pins the inviter's key from the invite;
  - the inviter receives the joiner's key in the handshake [V M0].
- **The invite:** carries the inviter's public key and the addresses it can be reached at; M0's form is
  `pe1:<key, hex>@<addr>,<addr>,...` [V].
  - The joiner tries the addresses and accepts only a handshake that proves the pinned key. A wrong key fails
    the handshake [V M0].
  - The production form adds a version, an expiry and a compact encoding. Whether it adds a one-time token is
    still open [I].
  - **For a join from a cut** (app.md draft 7, 4) it also pins the epoch it was made in and a hash of that
    epoch's sorted members, which the joiner checks the welcome's list against (6.4) [1.12; pe-net-crypto's
    `Invite` gains them on @engine-architect's join branch].
- **One key, two protocols:** the TLS raw key is the member's signing key, so the two uses must not overlap.
  - TLS 1.3 signs its CertificateVerify under its own context string.
  - Entry signatures (seam S1, WS-agree) need their own prefix, for example `"pe.entry"`, so that neither
    signature can stand in for the other.
  - Ed25519 verification uses `verify_strict` everywhere, since governance relies on refusing small-order keys
    [I, @design-reviewer's L2].

### 2.3 Admission is an explicit welcome

**Rule:** a joiner is admitted when it receives an application-level **welcome** message from the inviter,
never when the handshake completes.

- **Why:** in TLS 1.3 the client finishes its handshake before the server has checked the client's key.
- **Seen in M0** [V `win-loopback-allow-refused.log`]: the inviter refused a joiner's key, and the joiner
  still first reported "connected". It learned of the refusal only when the connection closed.

What follows from the rule:
- **The joiner:** sends nothing above the transport (no entries, no state requests) until the welcome
  arrives, and treats a close before the welcome as a refusal.
- **The inviter:** decides admission on the key the handshake proved: membership, bans, vouching, and an
  invite token if one is used. It then sends the welcome, or closes with a reason code.
- **When:** only after QUIC's handshake is *confirmed* (HANDSHAKE_DONE, RFC 9001 4.1.2), not merely completed.
  The welcome is the admission decision itself [@chunks-reviewer's addition].
- **The welcome carries [I]:** the version and self-test comparison of section 1, and the world's identity.
- **A welcome admits a connection, not a member.**
  - It is one peer accepting one connection.
  - Joining the session is pe-agree's join, decided at a cut.
  - Every later connection between the joiner and another member gets its own welcome, judged from the agreed
    governance (membership, bans), never from one peer's opinion. So M3's mesh and relays inherit no
    inviter-centred admission.

### 2.4 Reaching a peer behind a host firewall: simultaneous open

**Rule:** both peers send first.

- **The problem:** a host firewall that blocks unsolicited inbound UDP stops a joiner's first packet. Windows'
  firewall does this; seen in M0 [V]:
  - the active profile is BlockInbound, and the WSL Hyper-V firewall's default inbound action is Block;
  - a QUIC joiner, and a plain-UDP control, both got no answer.
- **The rule in practice:** the joiner's addresses reach the inviter, and each side sends a few packets to the
  other's addresses from its QUIC socket before and while the joiner dials. The firewall then sees the joiner's
  packets as replies.
- **How the joiner's addresses reach the inviter:**
  - **From a member already connected to both:** for every connection after the first. That member is the
    rendezvous.
  - **The first connection in M1, by default: Windows' own "allow access" prompt** (the user's ruling: "(b) Allow prompt (rec.)").
    - The first time pe-app opens its socket on a Windows machine, Windows asks the user whether to allow it on
      their networks. The user's click creates the firewall rule, which is the user's go the coordinator's
      ruling asks for. pe-app creates no rule itself.
    - After that, the inviter accepts a joiner's dial directly.
    - pe-app says before the first listen what the prompt is for, and which networks to tick: private networks
      for a LAN, and whichever network the user's VPN shows as [I].
    - The prompt appears only in an interactive desktop session. Headless runs (CI, Session 0) and M0's test
      under WSL and Hyper-V never see it [I], so they use the fallback.
    - Declining the prompt usually leaves persistent *block* rules for the app, so the prompt doesn't return
      [I, @design-reviewer]. pe-app detects that state, uses the fallback, and tells the user how to undo the
      block if they want direct connections.
    - The rule is tied to the executable's path, so a build at another path prompts again. At the two-machine
      checkpoints, a new prompt after a new build is expected, not a fault.
  - **The fallback: a two-way invite** [I].
    - It is used when the prompt was declined or never shown, or the inviter isn't on Windows behind such a
      firewall.
    - The joiner dials the invite's addresses first.
    - If nothing answers within 3 s, it shows a short reply code: its key, its addresses, and the invite's id.
    - The user pastes the code into the inviter, and both sides then send at once, which needs no change to
      either machine.
  - M3's hole punching inherits the same channels.
- **Seen in M0** [V `win-server-linux-client-punched.log`]: three small packets from the inviter's socket to
  the joiner's address let the Linux joiner's handshake through to Windows.
- **Not done:** pe-app adding a firewall rule itself, at install or at run time. That would change the user's
  machine without their click (coordinator ruling).
- **Tests:** every test runs with no helper node (Q9). Hole punching through NATs and member relays are
  WS-net's M3 scope; this rule is their first step.

### 2.5 The security code is tested and reviewed on its own

Coordinator ruling, for each of the QUIC keys, the adapter port and the provider, when they land in pe-net:
- **Their own tests:**
  - the RFC 9001 vectors (header protection A.2, retry tag A.4, the Initial keys);
  - negative tests: a wrong key, a tampered packet, a replayed packet.
- **More tests** [I; the fuzzing and the last four from @design-reviewer]:
  - Wycheproof AES-GCM vectors;
  - a handshake against a known-good QUIC implementation, in a dev-only test outside the shipped graph;
  - fuzzing of what pe-net parses and of the handshake path, including a crafted hello and welcome in one
    flight, the path a hostile peer would use (@design-reviewer): done as 9's test 6 describes;
  - that the joiner sends nothing above the transport before the welcome;
  - a QUIC key update, and the Retry token;
  - that secrets are zeroized on drop;
  - that an invite or reply code with non-ASCII or malformed text is an error, never a panic (the M0 parser
    panicked on non-ASCII);
  - that no path in the glue unwraps on a peer's input: M0's retry tag and header-key wrappers did, as quinn's
    own adapter does, and pe-net returns errors instead [@chunks-reviewer's Lows].
- **Reviewer:** @design-reviewer, not the author.

### 2.6 What M0 measured (for scale only)

Each figure is from one run on one machine, at idle priority with other work running [V, the M0 report's
table]:

| What | Measured |
|---|---|
| Handshake | 2-5 ms (loopback, and between Windows and WSL Linux) |
| Small round trips (32-1,024 B), datagrams or a stream | 0.06-0.32 ms at p50 |
| One stream | 159-339 MB/s |
| Datagram round trips during a bulk transfer | rise to 0.6-1.7 ms at p50 |
| Largest datagram payload, default path MTU | 1,162 B |

The rise under load comes from the two kinds of traffic sharing one connection's congestion window. The rate
budget and the priority between lanes decide it (section 4) [I].

## 3. Seam S4: lanes and delivery

### 3.1 The interface

The shape is the plan's (appendix A) and @engine-architect's seams list: lanes protocol, action, pose, repair and
bulk, in that priority; pe-diverge's four repair messages go on the repair lane [I for the rest].

```rust
pub type PeerId = [u8; 32];                    // the peer's Ed25519 public key (2.2)
pub enum Lane { Protocol, Action, Pose, Repair, Bulk }   // priority order

pub trait Transport {
    fn send(&mut self, to: PeerId, lane: Lane, bytes: Bytes);  // never blocks; see 3.2 for what each lane promises
    fn poll(&mut self) -> Option<Received>;                    // Received { from, lane, bytes, at: HostTime }
    fn link(&self, peer: PeerId) -> LinkStats;                 // 4.4
    fn events(&mut self) -> Vec<NetEvent>;                     // link up, degraded, down, saturated; join requests (6)
}
```

pe-agree, pe-diverge and pe-world give pe-net opaque bytes and never see QUIC. pe-net never decodes a payload.

### 3.2 What each lane promises

| Lane | Carries | Delivery | Over QUIC |
|---|---|---|---|
| Protocol | pe-agree's messages: proposals, votes, cuts, joins and leaves | Reliable, each message once, any order | Datagrams, repeated until acknowledged (3.3); a large message on its own stream |
| Action | signed entries: inputs, hand entries, edits, governance | Reliable, each message once, any order | As Protocol, below it in priority |
| Pose | display-only poses that are not entries (a remote head and body between entries) | Newest only: an unsent pose is replaced by the next, never queued; a late one is dropped | Datagrams, never repeated (3.4) |
| Repair | pe-diverge's NodeRequest/Reply, RecordRequest/Reply | Reliable, each message once, any order | One unidirectional stream per message (3.5) |
| Bulk | blobs fetched by hash; state for a newcomer | Reliable, each message once, any order | One unidirectional stream per message, lowest priority |

Rules for all lanes [I]:
- **No order.** pe-net promises no order between messages, on any lane. Receivers order by what the bytes say:
  a chain's sequence number, a cut's height. That's what lets Protocol and Action use repeated datagrams, and it
  keeps a loss on one message from holding up another (no head-of-line blocking).
- **Once.** The receiver drops duplicates, so each message is delivered to the caller once.
- **Per link.** Everything is per peer pair: one connection, one budget (4), one set of queues. A slow peer slows
  only what is sent to it.
- **On a link going down** (v0.1.3 transport audit, L1 and L2), the caller gets `LinkDown`. If the link is
  redialled (6.5), the messages it still owed (Protocol and Action not yet acknowledged, stream messages not yet
  handed to QUIC, lane streams opened and not yet acknowledged whole) and every message sent to the peer while it
  is down are kept, up to `ORPHAN_CAP` (8 MiB) per peer. They go into the link of the connection that takes the
  peer's place, ahead of anything sent after it, in order, and leave once it opens [V `pe-net/tests/core.rs`
  `what_a_redialled_link_owed_and_what_was_sent_while_down_arrive_on_the_new_one`]. One the peer got, its
  acknowledgement lost, arrives twice; pe-agree ignores duplicates. Otherwise (no redial, a redial that ends
  without a link, or past the cap) they are dropped and counted (`Core::no_link_drops`, the handle's
  `no_link_drops`), as is a message to a peer with no connection at all. pe-agree recovers what the other side
  lacks through its own protocol, as it must anyway for a peer that was away: its head announcements reveal the
  hole, and its fetch fills it.
- **Reliable means per connection** [@design-reviewer's Low 1 on v1]. The lane state lives with the QUIC
  connection. When another connection to the same peer replaces an established one (6.2: a duplicate that wins on
  the lower key), what the old link owed is carried to the new one the same way (@engine-architect's M1 on the
  audit's fixes) [V `pe-net/tests/core.rs`
  `what_an_established_link_owed_goes_on_the_duplicate_that_replaces_it`]. Poses are never carried: a pose is
  newest-only (3.4). pe-agree still never relies on pe-net alone for a message it needs.

### 3.3 Protocol and Action: reliable small messages over datagrams

Each message is sent once, with a little bounded redundancy so a single lost datagram usually costs nothing,
and retransmitted only after a timeout. Repeating every unacknowledged message in every datagram (draft 1)
would multiply bandwidth by the datagrams sent per round trip, not by the loss rate: about six times at 60
datagrams/s and a 100 ms RTT. On a thin link, new messages would then wait behind repeats of old ones, which is
R18's failure again [@design-reviewer's High].
- **Numbering:** pe-net numbers each message per peer and per lane: `seq` = 0, 1, 2, ...
- **Acknowledgements:** every datagram to a peer carries, per lane:
  - the highest seq received in order from that peer;
  - up to `N_ack_ranges` ranges received after it, as QUIC's ACK frame does.

  An acknowledgement applies only to messages this side has already transmitted: one covering a seq still
  queued (a replayed datagram, or a peer acking ahead) leaves it queued (found by fuzzing, 9).

  Ranges rather than a fixed bitmap, so a full second of messages in flight still fits.
- **First send:** a new message goes in the next datagram to the peer, Protocol before Action.
- **Bounded redundancy:** a message of at most `L_redundant` bytes also rides in the next `r - 1` datagrams to
  that peer (`r` = 2). This is rollback netcode's way with its tiny inputs: one lost datagram then costs no round
  trip. A ride only ever takes space that would otherwise go unused [@shader-lang, found building lanes.rs; V]:
  - **piggyback only:** it rides in a datagram that goes out anyway, for a new message, a retransmission, a
    pose or a due acknowledgement, after all of those. pe-net never sends a datagram for rides alone;
  - **only on a link with room:** rides are optional bytes, like Bulk, and stop when the link shows
    it is full (4.2's ride gate: the delay guard and a budget check). Every byte then goes to new data and
    retransmissions.

  Without these two rules, the lanes test's 16 kbit/s cell failed: rides took a thin link's capacity, as the
  repeats did in draft 1.
- **Retransmission:** a message still unacknowledged after `RTO = srtt + max(4 * rttvar, T_rto_min)` goes again
  in the next datagram, and the timer doubles on each further loss, up to 64 RTOs (as QUIC's PTO, RFC 9002).
  As QUIC's probe count does, the doubling resets when an acknowledgement covers a message not yet acknowledged:
  every message still pending goes back to the base RTO. Without it, a message lost in an outage waits out its
  doubled timer after the link is back: 1.3 s after a 2.5 s outage and 2.6 s after a 10 s one at a 20 ms RTT,
  128 ms and 48 ms with the reset [V `pe-net/tests/core.rs` `after_an_outage_the_missed_actions_arrive_within_a_second`;
  up to 64 RTOs in general, over 10 s at a 100 ms RTT [I]].
  - New messages and retransmissions share their lane's queue, oldest first.
  - Every byte counts against the budget (4).
- **Acknowledgement-only datagrams:** a peer with nothing to send sends one within `T_ack` of receiving.
- **Large messages:** a message larger than half a datagram's payload goes on its own unidirectional stream
  instead, at the stream priority of its lane. That covers, for example, an edit carrying a small simulation blob
  (up to 1 MiB, `docs/spec/world-model.md`), and pe-agree's fetch answers.
  - **No receive window on a stream** (v0.1.3 transport audit, L4): a datagram's seq more than
    `N_ack_ranges` x 64 past the lowest hole is dropped unacknowledged, and its sender repeats it. A stream's
    seq is taken however far ahead it is, still once: nothing repeats a stream, so a fetch answer that arrived
    behind an unfilled hole used to be discarded after QUIC had delivered it, and asked for again. The receiver
    keeps what arrived above the hole as ranges, so its memory and its acknowledgements go with the holes, not the
    messages [V `lanes::tests::a_stream_message_far_past_a_hole_is_delivered_once`,
    `the_receive_set_matches_a_plain_set`]. The cost, accepted: a hostile member can open one stream per sparse seq,
    about 48 B of ranges each (a million streams, ~48 MB). That is flooding, which an admin's kick answers (v0.1.3
    ruling 3a), and each stream costs the sender more than it costs here.
- **The cost:** wire bytes over payload bytes stay near `1 + (r - 1) × (share of small messages) + loss` while
  rides are on, and near `1 + framing + loss` on a thin link, where they're off. Both counts are pe-net's: its
  datagram bytes over its message bytes. At the IP layer, 30-byte actions can never come near 1.5: each packet
  adds about 57 B of IP, UDP, QUIC header, AEAD tag and frame header [I: 28 + about 11 with our 8-byte
  connection ids + 16 + 2]. Section 9 tests that it stays under 1.5 with 1 % loss, over quinn on a thin shaped
  link.
  So far that's shown only with the budget handed to the lanes: 1.30, at 2,000 B/s of pe-net datagram bytes,
  with a 30-byte action every second frame at 60 Hz and rides off [V `pe-net/src/lanes.rs`, budget set to the
  link's capacity].

### 3.4 Pose: newest only

- **One slot per peer:** `send(peer, Pose, ...)` replaces any pose not yet sent to that peer. A caller with
  several pose sources (head, two hands) packs them into one message per frame.
- **When it's sent:** only when the budget has room after Protocol and Action. A pose is never repeated.
- **On arrival:** a pose older than the last one delivered from that peer (by its seq) is dropped.
- **Under a tight budget,** poses thin out on their own (fewer per second). That's continuous by construction,
  with no levels (A3 of review file 01).

### 3.5 Repair and Bulk: streams

- **Each message** is one unidirectional QUIC stream: written, then finished. The receiver delivers it when the
  stream ends.
- **Priority:** Repair above Bulk (quinn's stream priority), both below datagram traffic in pe-net's queue (4.2).
- **Limits:**
  - at most `N_streams_in` incoming streams open at once per peer (QUIC flow control). At the peer's limit a
    sender's message waits, it is never dropped [V `pe-net/tests/core.rs`, 200 Repair and 200 Bulk messages each
    way: before 1.10, one side received 62 of the 200 Repair messages]. pe-net's own records (the hello, welcome, up and lifecycle records)
    wait in the connection's queue, highest priority first, and at most one lane message waits there with them;
    the rest stay in their lanes' queues, where the lane order and the delay guard (4.3, Bulk only) still apply.
    That one message takes the first credit that frees, even if it is Bulk and a Protocol message waits in its
    lane: an inversion of one message at most. Repair and Bulk streams not yet fully handed to quinn (the delay
    guard holds Bulk mid-write) keep at most half of `N_streams_in`, so Protocol and Action messages on streams always have the other half (both sides run one
    build, so the peer's limit is the sender's own) [@design-reviewer's Lows on 9e71ac4c]. The peer's
    credit arrives in a packet, and each packet reruns the send path. pe-net gives the caller no signal of how
    much waits [I: a queue-depth signal is out of scope (coordinator)];
  - an Action message on the stream path that is the same to the byte as one still waiting in its lane, or on a
    stream the peer hasn't acknowledged whole, isn't queued again: a peer far behind asks for what it missed again
    before the last answer has gone out, and the copies held up everything behind them for minutes. Only what is
    still there counts, and all of that arrives, so nothing is forgotten;
  - at most `L_bulk` bytes per message. Larger transfers are split by the caller, for example by hash ranges of a
    blob's chunks.
- **A request and its reply** are two messages. pe-diverge matches them by content (the root), as its spec says,
  so pe-net needs no request ids.

### 3.6 Framing

- **A datagram:** a 1-byte format version (2 since the voice lane; a version-1 datagram is refused, as both sides
  run one build), the acknowledgements, then items `(kind, seq, length, bytes)` with varint fields, then optional
  pe-net control records (clock samples, 5.2). The item kinds are Protocol (0), Action (1), Pose (2) and Voice (5,
  3.7); Repair and Bulk never go in datagrams.
- **Varints** are QUIC's variable-length integers (RFC 9000 16), always in the shortest form that holds the
  value. A longer form is a protocol fault: every message has exactly one encoding. [V: the long fuzz run found
  a hello whose token length 40 was written in two bytes and accepted; pe-net now refuses it.]
- **A stream:** a 1-byte kind, then its bytes to the stream's end. The kinds are:
  - a lane (0-4), followed by a varint seq and the message;
  - the hello (`0x80`), the welcome (`0x81`) and the up record (`0x82`) of 6.3-6.4, each bounded (4 KiB, 1 MiB,
    empty), the rendezvous record (`0x83`) of 6.7, a key, a session tag (4 bytes) and at most 16
    addresses, and the note (`0x84`) of 6.11, its number (4 bytes) and at most 64 bytes.

  Any other kind, a Pose on a stream, or a stream over its bound is a protocol fault (code 6).
- **Limits:**
  - **The datagram payload** is QUIC's `max_datagram_size()`: at least 1,162 B at QUIC's minimum path MTU
    [V M0], more after path-MTU discovery.
  - **One message:** up to `L_msg` on Protocol and Action, `L_bulk` on Bulk.
  - **Anything over a limit** is a `Fault` naming the peer, never a panic (the plan's "no panics on a peer's
    input").

### 3.7 Voice: pe-net's own lane

In-game voice (AV1) is network presentation, never simulation input (user ruling). Its lane is pe-net's,
not one of seam S4's: the simulation's `Transport` neither sends nor receives voice, by construction (coordinator
ruling C4).
- **The voice end:** `NetHandle::voice()` splits off a `VoiceEnd` (`Send`; the app's voice thread owns it), with
  bounded channels of its own (16 out, 256 in), so voice never shares the simulation's command queue. Its `send`
  queues one packet for every link whose send side is open, which is every admitted peer and never one still in the
  welcome exchange (6.4); its `poll` returns `(from, bytes, at)`. pe-voice's packet is opaque bytes to pe-net. Nothing
  on it blocks: a full channel drops the packet and counts it. Arriving voice goes to the voice end only, and until
  one is taken it is dropped and counted [V `pe-net/tests/thread.rs`, `tests/core.rs`]. There is one voice end per
  `NetHandle`: once it is dropped, `voice()` returns `None` for good and arriving voice is dropped and counted.
- **Delivery:** datagrams only, each packet sent once, never acknowledged or repeated. The per-lane seq only drops
  duplicates (a window of 64). No order, as on every lane: the receiver's jitter buffer orders by pe-voice's frame
  index.
- **The queue** (per link): at most `N_voice` packets, the oldest dropped past it, and a packet still waiting
  `T_voice_age` after it was queued is dropped when its turn comes. On a link without room, voice thins out, as poses
  do. A packet that doesn't fit the datagram being built waits for a later one without holding back the smaller ones
  behind it. A silent link (6.5) takes no voice: its queue ages out.
- **Priority** (coordinator ruling C3): after the pose and before Repair (4.2) in each datagram. Voice counts against
  the budget, but not in the ride gate's reliable send rate, and `D_guard` doesn't hold it (4.3). Within a datagram,
  Protocol and Action go first. That order alone doesn't keep voice from delaying Actions: quinn's datagram buffer is
  a FIFO of a few datagrams and quinn writes datagrams before stream frames (@shader-lang's Medium 1 on 530aa35f).
  So voice goes into a datagram only while (coordinator rulings, 11-28):
  - **the buffer gate:** quinn's datagram buffer holds less than one datagram, so voice handed to quinn never stands
    ahead of a newer Action, and a buffer kept full of voice doesn't starve Repair's stream frames;
  - **the voice guard:** the link's queueing delay (`srtt - base_rtt`, 4.3) is under `D_voice_guard`; once it reaches
    it, voice pauses until the delay is below half. On a thin link the queue builds in the network, past quinn's
    buffer, where the buffer gate can't see it. `D_voice_guard` is not `D_guard`, which healthy Wi-Fi crosses.

  What holds: on a 64 kbit/s link with one talker at the real bitrate, action p99 stays within 2x of the quiet
  link's and the slowest Repair within 1.5x (measured: p99 372 ms against 275, Repair 329 ms against 286; with the
  buffer gate alone, 2,502 and 2,700 ms), while only about 7 % of voice gets through [V
  `on_a_64_kbit_link_a_talker_thins_out_and_actions_and_repair_keep_their_time`]. On an unthrottled link voice adds
  no measurable wait, none of it is dropped as stale and every packet is heard [V
  `on_an_unthrottled_link_no_voice_is_dropped_as_stale`, `a_talking_speaker_barely_delays_repair`]. What doesn't:
  - the first trip: one Action in that cell waited 1.2 s [V], from the queue built before the guard first paused
    voice [I];
  - after a route change to a path more than `D_voice_guard` longer, voice pauses until `base_rtt` catches up, up to
    about 30 s (`W_base`) [I];
  - it is untested on jittery Wi-Fi.

  The last two are follow-ups for the delay guard's rebuild (a short-window minimum of raw RTT, with a re-base).
- **The tier, per link** (draft 1.18; `voice_tier.rs`): the app sends two encodings of the same voice, each through
  `VoiceEnd::send` with its tier: Normal (about 24 kbit/s, one 20 ms frame per packet) and Low (12 kbit/s VBR,
  at most wideband, three frames per packet, 60 ms). Each link takes only its own tier's packets, so one thin link
  never lowers what the others hear. The choice is the sender's, from what its queue already sees, and it changes
  only what voice asks for: the order, the gates and `T_voice_age` above are unchanged, so Protocol, Action, Pose and
  Repair keep their place.
  - **Down:** a `T_tier_window` (1 s) in Normal with at least `N_tier_min` (10) packets offered and more than a fifth
    of them dropped (full or stale, so the buffer gate and the voice guard count) moves the link to Low.
  - **Up, by probing:** a link in Low that carried voice with nothing dropped for the probe wait, `T_probe_first`
    (5 s), moves to Normal. A probe that drops within `T_probe_trial` (2 s) is back in Low at once and waits
    `T_probe_after_fail` (80 s) before the next (coordinator ruling, 11-29: a thin link pays its probe's spike once,
    not through a ramp); the wait is back at `T_probe_first` after `T_stable` (60 s) in Normal. A window without
    voice counts neither way, so a quiet link never probes.
  - **Start:** every link starts in Low, so a thin link never pays Normal's first trip; a healthy one is in Normal
    after `T_probe_first` of talking [V `on_an_unthrottled_link_no_voice_is_dropped_as_stale`].
  - **The switch:** after a move up the link still takes Low packets for `T_low_grace` (60 ms), so the frames of
    the Low packet being filled still go; the receiver drops those it then hears twice. A move down needs none.

  - **Probing costs:** a probe must not overfill a thin link before the guard sees it, so it fails as soon as the
    voice guard closes, and a window in Low counts toward the wait only while the link's queueing delay stayed under
    `D_probe` (15 ms): a link whose delay rises under ~12 kbit/s of voice has no room for twice that.

  What holds, on links thin from the join (so `base_rtt` is the thin link's own; AV1's cells above switch the
  shaper on after it, which leaves `base_rtt` at the unthrottled 20 ms and makes the voice guard read a thin link's
  serialization as queue), 20 s, one talker:
  - 64 kbit/s with the cell's actions and a Repair message every 10 s: 891 of 1,000 frames heard; action p99 322 ms
    against 254 quiet, the slowest Repair 307 against 276 [V `on_a_64_kbit_link_most_of_a_talker_is_heard`];
  - the same with a Repair message every second (the link about nine-tenths full before voice): the tier can't
    make room that isn't there, 348 heard, and actions (1.2x) and Repair (1.1x) keep AV1's thresholds [V
    `on_a_full_64_kbit_link_the_gates_still_hold_with_the_tier`];
  - with no Repair: 980 heard, action p99 132 ms against 34, from one failed probe (63 ms with probing off) [V,
    printed by `explore_the_64_kbit_cell`];
  - a thin 32 kbit/s link and a fast one from the same talker at once: Low toward the thin one, 852 of 1,000 heard,
    Normal toward the fast one, every frame heard [V
    `one_talker_runs_low_toward_a_thin_link_and_normal_toward_a_fast_one`];
  - unthrottled: Normal after the first probe wait, every frame heard across the move up [V
    `on_an_unthrottled_link_no_voice_is_dropped_as_stale`].
  Untested: jittery Wi-Fi, where `srtt - base_rtt` swinging past `D_probe` would keep a link in Low [I].
- **Limits:** a voice packet is `L_voice_min` to `L_voice` bytes. A larger one is refused at send and counted. A
  peer's item outside that range, or a datagram with more than `N_voice` voice items (this build never sends either),
  is a framing fault, so a datagram can't carry hundreds of near-empty items. Each link's arriving voice is held to
  one packet per `T_voice_in` on average with bursts of `T_voice_burst` (a GCRA bucket); past it a packet is dropped
  and counted, so one peer can't take the voice end's shared queues from the others. A voice item on a closed receive
  side is lane traffic before the welcome, a protocol fault (6.4). Per-speaker rate and decode limits are pe-voice's
  (voice-design.md 3).


### 3.8 Two without a link: through a third member

Two members behind their own routers may never reach each other, while both have a link to a third. The game above asks each of them for places, for a start and for much else by itself, so without
a link the two would be cut off from each other in all of that. pe-app lays one layer around the `Transport` (`pe_app::through::Through`): whoever sends to such a member sends as ever.

- **Where all are linked it sends nothing.** Once a member's direct link has been missing for 2 s, those with a link are asked whom they reach (`K_ASK`, `K_REACH`), once a second as long as it is missing. Only direct
  links count, and what was passed on is never passed on again: one hop.
- **Sealed** (`pe_net_crypto::sealed`): each of the two makes an X25519 share and signs it with its member key over the session's line, both members, and the other one's share as far as it is known. HKDF-SHA256 gives a
  key for each direction. A message is `number u64 ‖ AES-256-GCM(bytes) ‖ tag 16`, with the lane in the nonce and as the associated data. Each lane counts by itself, and a number counts once in it, however many overtake it
  (up to 4096 left out are remembered). So whoever passes it on can keep it back, and can't read it, change it, make one up or have it count twice. A message gets 54 bytes longer: the first 8 bytes of both keys and a
  mark of 4 for the pair of keys are in front.
- **Beginning anew:** whoever begins anew makes a new share. The other one takes it in place of the old one and keeps their own; a share made earlier than the one known is left aside.
- **Members only:** the one who passes on and the one who gets it both look at who belongs to the session now.
- **A change of the way looks like a link that goes down and comes up**, since what was under way may be lost. A direct link takes the way's place once it has been good for 3 s. After 1.5 s without a word another
  member who reaches both takes over; with none the link counts as down after 6 s.
- **`LinkStats`:** each of the two says four times a second how many bytes of each lane have come. What is queued, unacknowledged and owed follows from that.
- **The third one's line:** of large messages (over 1 KiB) the sender has at most 1 MiB of each lane under way. The third one keeps 2 MiB for each pair and lane, or what the line carries in a second if that is more, and
  hands it on as fast as the line goes, while less than 256 KiB of that lane is on its way to the same member: its own goes first. One message a second goes on in any case.
- **Nothing goes missing in silence:** if more comes than the third one keeps, or it loses the link to whom it is for, it tells the sender (`K_LOST`), and the way begins anew.
- Voice (3.7) doesn't come this way.

## 4. The rate budget v0

It replaces R18's level ladder (D56) and its delay-gradient estimator, which were tuned on an oracle signal
(review file 01, defect 10).

### 4.1 What it reads

Only what a real endpoint observes [the plan's rule against oracles]: QUIC's congestion window and its
smoothed and minimum round-trip times, lost packets and congestion events, all from quinn-proto's path
statistics. The harness reports nothing else to it. The window is the congestion controller's own, read from its
metrics: the outage probe (6.5) opens quinn's send gate during an outage, but never the budget [S quinn-proto
0.11.19: `PathStats::cwnd` is the gate's `window()`].

### 4.2 The budget and the queue

- **The congestion controller is QUIC's:** quinn's Cubic, inside pe-net's outage probe (6.5), which changes
  nothing while acknowledgements arrive. It handles pacing, loss recovery and
  congestion response, with loss as a signal as well as delay, so fq_codel and CAKE routers are covered
  (defect 10's gap) [S quinn-proto; I].
- **pe-net's own queue, per link:** on every wake-up, pe-net hands quinn only what the controller lets out now,
  in priority order:
  1. Protocol;
  2. Action;
  3. the newest Pose;
  4. Voice (3.7), never repeated, after dropping what has waited past `T_voice_age`, and none on a silent link (6.5);
  5. Repair;
  6. Bulk.

- **The budget:** `cwnd / srtt` bytes per second, from quinn-proto's public path statistics (`cwnd`, `rtt`).
  quinn-proto keeps its bytes-in-flight count private [S `connection/mod.rs`, `pub(crate) fn
  bytes_in_flight`].
- **Priority holds only if quinn's buffers stay small** [@design-reviewer's Medium 2]. pe-net relies on quinn's
  own backpressure:
  - **Datagrams:** `datagram_send_buffer_size` is set to about `N_dgram_buf` datagrams. pe-net hands over a
    datagram only when `send_buffer_space()` has room for it [S `connection/datagrams.rs`], so quinn never drops
    an old datagram to make room.
  - **Streams:** `send_window` (bytes accepted from the application across all streams [S
    `config/transport.rs`]) starts at `W_send` and follows the line (below). pe-net writes Repair and Bulk messages in
    chunks of at most `L_chunk`, each gated by the budget, and a write that quinn blocks waits in pe-net's queue.
  - **Inside a packet,** quinn-proto writes DATAGRAM frames before STREAM frames [S `connection/mod.rs`,
    `populate_packet`]. So Protocol, Action and Pose datagrams already handed to quinn go out ahead of any stream
    data it holds.
  - **Between Repair and Bulk,** quinn's stream priority decides.
- **The stream window follows the line** (`pe-net/src/window.rs`). quinn counts all that the peer hasn't acknowledged in
  `send_window`, so a fixed one lets no more than itself through in a round trip: 64 KiB made joining a large world take 7 s at 2 ms
  there and back and 28 s at 120 ms [V, @harness-eng, The Mercaz]. On a link between players, at each `drive`:
  - it doubles each round trip in which stream bytes waited for room, until the delay guard (4.3) shuts for the first time;
  - a shut guard (srtt's, or the fast queue signal of 4.5 at `D_guard`) or a silent link (6.5) takes it back to `W_send`
    in the same step. Cubic's own window is no help there: it gives way to loss alone, and a deep buffer loses nothing;
  - from then on it grows by a quarter each round trip. Opened to Cubic's window at once, it would fill the router's buffer again
    each time, since the guard sees a queue only a round trip after it began (@design-reviewer);
  - it is never more than `W_send` past `cwnd`, so no more than `W_send` waits unsent in quinn, nor more than `W_send_most`. Unused for 2 s,
    it starts at `W_send` again.

  Tests, not run yet: `window.rs`, and in `pe-net/tests/core.rs` `a_world_comes_as_fast_as_a_long_line_carries_it`,
  `a_world_on_its_way_leaves_the_actions_their_time_on_a_thin_line`, `two_who_give_a_world_at_once_share_a_thin_line`,
  `a_queue_that_counts_as_the_line_s_own_delay_does_not_grow`, `after_a_break_a_world_does_not_go_out_all_at_once`
  and `a_wide_window_puts_no_more_into_an_outage`. Browse connections and the standing ones (6.12) keep a fixed window.
- **The ride gate:** rides (3.3) are optional bytes, so they need a sign that the link has room. `cwnd / srtt`
  alone isn't one: quinn's Cubic doesn't grow the window while the sender is application-limited (quinn-proto
  0.11.19 `cubic.rs`, `on_ack`), and even its 2,400-byte minimum over an 80 ms srtt reads 30,000 B/s, fifteen
  times a 16 kbit/s link (2,000 B/s) [@design-reviewer's Medium on draft 1.3; S]. Rides are on only while both hold:
  - **the delay guard (4.3):** `srtt - base_rtt` is under `D_guard`. Once it reaches `D_guard`, rides stay off
    until it is back under `D_guard / 2`. Without that band they would flap: rides build the queue, which stops
    them, which drains it [I]. This catches a thin link once its queue reaches about `D_guard`;
  - **the budget check:** the budget is at least `K_redundant` times the reliable send rate. That covers a link
    whose congestion response has already cut `cwnd`. The rate counts wire bytes (each message with its
    framing, as the budget does) of Protocol and Action messages first sent, over a one-second window that
    slides and updates at each first send. So at the start of a burst, rides add at most about
    budget / `K_redundant` [I]. With `r` = 2, rides at most double the small messages' bytes, so a factor of 4
    leaves half the budget for poses, retransmissions and the low lanes [I].
- **What the gate doesn't see:** an AQM router (fq_codel, CAKE) keeps the queue short and drops instead, so the
  delay guard may never fire, and random loss looks like congestion loss. The loss-only cells of section 9
  measure what rides cost there; for M1 that's enough [@design-reviewer]. **Exit (open, N5):** if those cells
  show rides raising loss more than they save, a loss-aware rule comes before sessions with strangers, for
  example rides off for a few seconds to compare the loss.
- **Jitter:** on Wi-Fi, `srtt - base_rtt` often swings past `D_guard`, so the guard turns rides off where they
  help most. 9.7 measures the share of time rides are on, with a jitter cell; no rule change yet [I].

### 4.3 The delay guard for Bulk and rides

- **The problem:** a loss-based controller fills a deep router buffer before it backs off, which would add
  queueing delay to actions and poses.
- **The guard:** Bulk sends only while `srtt - base_rtt` is under `D_guard`, so it yields before the queue grows.
  Redundant rides follow the same guard, with a band (4.2). This is LEDBAT's idea, applied to Bulk and rides
  only [I].
- **Repair is not under the guard** (coordinator, @fable-reviewer). It sends whenever
  its share of the stream credit allows (3.5) and the link isn't silent (6.5), below datagram traffic and above
  Bulk. Under the guard, a delay
  that rose mid-session held it until `base_rtt`'s window rolled over: a Repair message sent just after a link
  slowed from 10 to 45 ms one way arrived 30.6 s later [V `pe-net/tests/core.rs`
  `a_repair_message_arrives_about_one_delay_after_the_link_slows`, red before 1.13]. At `n = 2` that failed every
  rung-2 attempt for as long [V, @engine-architect's K4 R4': 73 and 82 failures, splits of 26 and 37 s at 40 ms
  each way and 40-120 ms with jitter], and Wi-Fi-like jitter swings `srtt - base_rtt` past `D_guard` on and off
  (4.2). The cost: a large repair or join import (the join's state goes on Repair too) can add queueing delay to
  actions while it streams; pe-diverge's serving budget per peer (`B_serve`, `R_serve`, divergence.md 4.2) bounds
  its rate, and a queue takes the stream window back to `W_send` (4.2), so that no more than that of it is on its way. Bulk carries the blob transport's fetches (W7, blobs.md), so the guard holds them, the lowest of the
  app's traffic, behind every other lane. A guard rebuilt for
  `n > 2` (a short-window RTT minimum, a rise counted only with low-lane bytes in flight, small messages always
  passing) is a backlogged follow-up.
- **`base_rtt`** is pe-net's own minimum of the RTT samples over the last `W_base`. Without a window, a route
  change that raises the base delay would block Bulk for good [@design-reviewer's Low 3].
- **Measured in M1:** Cubic with the guard against quinn's BBR, on delay cells and on loss-only (AQM) cells
  (section 9).

### 4.4 A link that cannot carry its share

- **LinkStats** per peer: state (6.5), `srtt`, `min_rtt`, the budget in bytes per second, loss rate, the bytes
  queued per lane, the age of the oldest unacknowledged Protocol and Action messages, the Repair bytes read from the
  peer so far (`repair_in`, a message not yet whole among them), those that have left this machine's queues for it
  (`repair_out`), both from 0 on each new connection, and those the peer hasn't acknowledged whole (`repair_owed`). They
  tell a pull and its donor that a large reply, which arrives only whole, is on its way (divergence.md 4.2). So too
  `answers_owed`: the bytes of the Action lane's large messages, the answers with missed entries, that the peer
  hasn't acknowledged whole, by which pe-agree gives a player no more than its link soon carries (agreement.md). And
  `protocol_owed`: the bytes of all of the Protocol lane's messages that the peer hasn't acknowledged whole. That lane goes
  before the actions, so what can wait is held back by it before it's given to the lane (world-model.md 3.5b).
- **`LinkSaturated`** fires when the oldest unacknowledged Action message is older than `T_saturated`; `LinkOk`
  fires when that clears.
- **pe-net only reports.** It removes and demotes nobody, so what to do with a slow member is pe-agree's and
  the user's rulings' business [I; R18 and the trust survey].
- **Poses** thin out before anything else (3.4).

### 4.5 The browse gate: a rule across links (Q6)

The budget above is one link's, and quinn gives every connection its own congestion controller, so a browse reply
(6.9) would be one more flow competing equally for the member's uplink: a 32 MiB reply on a 10 Mbit/s uplink takes
about 27 s, builds a standing queue, and every member link's Action lane waits behind it while their own delay guards
pause Bulk and rides (@engine-architect's read). So browse sends under a gate of its own, across the member's links:
- **Only while every live member link lets its low lanes send:** each Up or Degraded link to a peer has its queueing
  delay under `D_guard` (4.3), none is Degraded, **and its fast queue signal is under `D_guard / 2`**. Otherwise browse
  replies wait, and the stream's flow control holds the rest.
- **The fast queue signal** (slice 4, @engine-architect's ruling): srtt sees a queue only once it has built, and on a
  thin uplink the browse had filled it by then. So each link also keeps the round trip of every Protocol and Action
  message sent once and acknowledged (Karn's rule; the lane's own delay, its ack timer included, since quinn keeps its
  latest sample private): a fast average (weight 1/2), less the least that average has been over `W_base` (kept in
  1 s buckets, as `base_rtt` is in 4.3), is the queue. The baseline ages so that a rise in the link's base round trip
  with no queue (a VPN path moving to a relay, a reroute) stops reading as queue within `W_base`, on the members' own
  clock; a lifetime least would shut the gate for the rest of that link's life (both reviewers' finding on slice 4).
  The signal is the least of the last `N_browse_fast` such values (a queue raises every sample, jitter only some), and is ignored once
  no sample has come for `T_browse_fast_stale` (a quiet lane says nothing; the srtt guard alone stands). The members'
  own guard (4.3) stays on srtt and `D_guard`.
- **At most `R_browse`:** a quarter of the smallest live member link's budget (4.2), at least `R_browse_min`, or
  `R_browse_alone` with no member link; a token bucket holding `T_browse_burst` of the rate, at least one packet and
  at most `L_browse_chunk` (4 KiB): on a thin uplink every byte past the gate is queue in front of the member link,
  and a full chunk after the browse waited would be 80 ms of it at 400 kbit/s.
- **Under it, the browse's own rate** (`browse::Rate`, one for every served browse, while member links are live): it
  starts at `R_browse_start` and doubles every `T_browse_step` up to a threshold, first `R_browse_ssthresh`; above it,
  it rises by a step every `T_browse_step`, the step starting at 1 KiB/s and doubling after each `T_browse_calm` without
  a shut. Each time the gate shuts, once, the rate is halved (never under `R_browse_min`), the threshold becomes that
  rate, and the step starts over. It rises only after a `T_browse_step` in which it held bytes back (a reply waiting on
  the bucket or the shut gate, not on quinn's window), and after `T_browse_rate_idle` with nothing held back it starts
  over at `R_browse_start`, keeping the threshold it learnt (RFC 7661's rule): a reader who browses cards for a while
  and then takes a copy starts it low, not at a rate it never used (@engine-architect's condition on slice 4). Alone,
  the browse runs at `R_browse_alone`.
- **Nothing ahead of the gate:** the Core hands a reply to quinn only in what the bucket allows, and only while the
  gate is open, when it drives each browse connection. quinn's send window (`W_send`) bounds what it holds unsent, so
  at most about one chunk is past the gate when it shuts [V `pe-net/tests/browse.rs`: a reply waits while a member
  link is Degraded, and keeps to the cap with none].
- **The measured rows** (slice 4, pe-net `tests/browse.rs`; an in-memory link, a member's uplink shared by its member
  link and the browse, 20 ms one way, a 30-byte Action to its peer every 33 ms, a stranger copying 16 MiB the whole
  time). The harness steps its own clock 1 ms at a time, so the numbers are the same on any machine and under any
  load. The bars (@engine-architect): the Action p95 within `D_guard` of quiet, and the browse still moving. Measured
  [V]:

  | Row | Quiet p50/p95 | Beside the browse | Browsed |
  |---|---|---|---|
  | 4 Mbit/s, 64 KB queue, 8 s | 21/21 ms | 21/21 ms | 767 KiB |
  | 400 kbit/s, 64 KB queue, 10 s, one browser | 23/23 ms | 23/34 ms (gate shut 4 times) | 454 KiB |
  | the same, two browsers at once | 23/23 ms | 24/35 ms | 467 KiB |
  | 4 Mbit/s, the member link jittering up to 10 ms each way, 8 s | – | – | 262 KiB (gate shut 6 times) |
  | 400 kbit/s, the member's Actions stopping once the fast signal reads past `D_guard / 2` | – | the gate open 4,030 of the last 5,000 ms | 160 KiB in 6 s |
  | 400 kbit/s, the member link's one-way delay rising 40 ms with no queue, mid-copy | – | the gate shut 30 s, open again from +30 s (`W_base`) | 158 KiB in the next 5 s, asked again |
  | 400 kbit/s, a browse open 10 s with nothing asked, then a copy | 23/23 ms | the first 2 s p95 103 ms, as a copy asked at once (103); the first 10 s 37 ms | 447 KiB in 10 s |

  A first 300 KiB copy beside an idle member link at 20 ms takes 4.3 s (the bar: 4 s, 4.5 accepted rather than
  reshape). On the thin link any copy's first 2 s reach an Action p95 of about 100 ms: the rate's slow start passes
  the link's rate before the fast signal halves it; the bar is over the 10 s. In the delay-rise row the browse the
  gate held for `W_base` has idled out (`T_browse_idle`, also 30 s) by the time the gate opens, and the reader asks
  again. The rows' reds, each failing its row [V]: the gate as first designed (srtt only, a 64 KiB/s floor, 64 KiB
  chunks, no rate) lets the thin link's p95 reach 994 ms; a signal on the least raw sample starves the jittery row
  (21 KiB); a signal that never goes stale holds the gate shut on a quiet lane (open 0 of 5,000 ms); a baseline that
  never forgets holds it shut after the delay rise (all 40 s, 1 KiB); a rate that rises whenever the gate is open
  starts the copy after an idle browse at 67 KiB/s (the first 2 s p95 152 ms against 121 for a copy asked at once)
  and lets two browsers reach 68 ms. The numbers hold for these links; others may tune them.

## 5. The clock

It keeps the old fault-tolerant midpoint and drops the frequency loop, converges before frame 0, then steers
gradually (the plan; review file 01; item clock-sync-frequencies-converge-before-frame-0-s). Every limit is in
seconds (the user's ruling: the tick rate is configurable per world).

### 5.1 Three times

- **`HostTime`:** this machine's monotonic clock, in i64 nanoseconds (seam S5). Never adjusted.
- **Session time:** `HostTime + offset`. The offset is the clock's only state, and it changes only as 5.4 and
  5.5 allow.
- **The frame:** `frame(t) = floor((session(t) - epoch) * rate)`, where `epoch` (frame 0's session time) and
  `rate` (the world's tick rate) come from the world, in the welcome.

### 5.2 Samples

- **Exchange:** each side sends a clock record to each peer every `T_sample`, every `T_sample_fast` while
  converging. These are pe-net control records in datagrams (3.6), never repeated, and ahead of every lane.
- **Four timestamps, as NTP:**
  - t1: my send, in HostTime;
  - t2: the peer's receive, in its session time;
  - t3: the peer's send, in its session time;
  - t4: my receive, in HostTime.

  Then the offset `θ = ((t2 - t1) + (t3 - t4)) / 2` (the peer's session time minus my HostTime), and the delay
  `δ = (t4 - t1) - (t3 - t2)`. The peer's time to answer drops out.
- **Only a ready clock answers** [the first two-machine run, @engine-architect]. Until a clock is
  ready (5.4), its session time is its own host clock, which can be days from the members'. A member that sampled
  it would move its target toward it and read its convergence jumps as a rate: the run's opener steered at
  `S_max` until `Pinned` and reported the joiner at -5.2e13 ppb (5.6). So a clock not yet ready ignores a sample
  request. A first member is ready at once, and a joiner samples only clock members, which are ready by rule
  (5.4), so a joiner always has someone to sample.
- **Filter** (kept from pe-app): samples from the last `W_clock`, and per `B_clock` bucket the one with the
  smallest δ, since a queued sample is biased by its queue. A peer's offset is the θ of the smallest-δ sample in
  its newest three buckets. Its error is within δ/2.

### 5.3 The target: the fault-tolerant midpoint

- **The values:** each connected member's θ, plus my own offset once my clock has started (it has frame 0's
  time: a first member at once, a joiner at its first Ready; both can be before frame 0 itself). Until then my
  offset is not a time yet, so the target is the members' alone (5.4). Counted, it halved a joiner's
  distance each round instead of closing it: from host clocks days apart, about 27 rounds, past `T_ready`
  [V `pe-net/tests/core.rs`, B's host clock two days ahead: before 1.11 B was ready at 5.5 s, after a
  `NotReady`, and the opener reported a `PeerRate` of -7.7e11 ppb; with 1.11, ready at 0.7 s and no clock event
  in 45 s].
- **The midpoint:** n values, t = floor((n - 1) / 3). Drop the t lowest and the t highest, and take the
  midpoint of the lowest and highest that remain.
- **Why this one:** with n ≥ 3t + 1, every honest target stays inside the honest range, and the honest spread
  at least halves per round, even against a member that tells each peer something different. A median doesn't
  have that property (review CM-1 of pe-app's clock).
- **With two members,** t = 0, so each moves to the middle.
- **At two and three members,** t = 0, so the clock tolerates no liar: one member can pull the target where it
  likes [@design-reviewer's Low 5]. That costs fairness, not safety. Frame stamps only bound back-dating, voids
  are decided at cuts, so a liar mostly hurts its own stamps [I].

### 5.4 Before frame 0: converge

- **A joiner** sets its offset to the target at once, each round, while it is not yet in the session. A jump is
  allowed here, since nothing has run.
- **Clock members are ready clocks** [rule, 1.11]: a welcome and a start cut name as clock members only members
  whose clocks are ready. Since only a ready clock answers (5.2), two unready joiners that each counted the other
  would both wait out `T_ready`. The M1 interim's welcome names only the welcomer [V by reading,
  @design-reviewer]. It holds with joins side by side (batch joins,
  app.md 4) too, by this chain: a welcome names present members only; a member is present only after its `Admit`; its
  `Admit` comes after its `JoinReady`; and that needs a ready clock. So a welcome never names a joiner whose clock isn't
  ready, though it may name one still taking the world, and two unready joiners never count each other
  (@engine-architect).
- **The target comes from the members, not from the inviter alone** [@design-reviewer's Medium 3].
  - Before the welcome, the joiner's only peer is the inviter, so one peer's word would set its clock.
  - So the joiner first connects to the members (6.7), and its target is the midpoint over the members it has
    samples from.
  - It needs samples from at least a quorum (two thirds, rounded up) of the members on the welcome's list
    (6.4), and from every one of them it can reach within `T_ready`.
- **It is clock-ready** when that target has moved less than `E_ready` for three rounds running. It then tells
  pe-agree, and pe-agree's join waits for that.
- **The order** (app.md draft 7, 4): the welcome, then the mesh, then the samples, then clock-ready, then the
  joiner's `JoinReady` to the welcomer, then pe-agree's start record (`JoinStart`) once the epoch is final.
- **The quorum counts the welcome's list, which the invite pins** (6.4) [1.12, @engine-architect;
  replaces 1.1-1.11's "the start cut's list, not the welcome's hint"]. The start record arrives only after
  clock-ready, so it can't be the list the joiner converges on. pe-app checks the welcome's list against the
  invite's pin, so a welcome altered on the way, or sent by anyone but the inviter, can't make the joiner ready
  on too few. The inviter itself is trusted for the list in M1, as for the world import (agreement.md 8; 6.4).
  - **pe-net starts converging when the welcome arrives,** before pe-app has checked anything. So pe-app acts
    on clock-ready (`JoinReady`) only after the welcome passed its checks. A welcome that fails them ends the
    join even if the clock is already ready, and pe-app closes the connections pe-net opened to the members on
    it (code 0, `Left`), so a rejected joiner doesn't stay connected to them.
  - **A ready joiner pulls nobody** [@design-reviewer's review of 1.12]: members count only the members on their
    own list (5.3), and a member puts the joiner on its list only when it admits it, after `JoinReady`, which a
    rejected welcome never sends. So the joiner's answers reach no member's midpoint before then.
  - **The start record's members** (E's, plus the joiner, less any leavers at E) go to `set_clock_members`,
    always, and the joiner connects to any it was missing (6.7). pe-app passes the list without its own key, as
    it does today (`others`, `pe-app/src/net.rs`): the list names peers, and an own key would raise the quorum
    (5.4) without ever being heard. The clock started at clock-ready, so the new list doesn't make it unready
    again. It steers (5.5) toward the midpoint
    over the members on the new list, since a clock counts only the members on its list, before frame 0 and
    after [V by reading `clock.rs` `set_members` and `tick`, `core.rs` `clock_round`].
- **If it isn't ready within `T_ready`,** that is a `ClockFault` (5.6), and the join fails with its reason.
- **A world's first member** has offset 0, and is ready at once.
- **A clock with no role yet** (a joiner's before its welcome) has no list to need a quorum of, and is never
  ready. It begins converging at the welcome. [V: pe-net's `clock` unit test; before this rule it reported
  ready after three rounds with no epoch.]

### 5.5 After frame 0: steer

- **No jumps after frame 0:** the offset moves toward the target at a rate
  `clamp((target - offset) / T_settle, -S_max, +S_max)`.
- **Bounded:** with `S_max` = 0.2 %, session time runs between 0.998 and 1.002 of real time. It never stops,
  never runs backwards and never skips a frame. At 60 Hz a frame's period changes by at most 33 µs.
- **Drift without a frequency loop:** a steady drift d between two machines leaves a steady error of about
  `d * T_settle`. That's 0.4 ms at 100 ppm, typical of PCs, and 4 ms at the 0.1 % fault limit [I, arithmetic].
  That's why the frequency loop can go.

### 5.6 Clock faults

**The rule** (review file 01, accepted into the plan): a clock that runs more than 0.1 % away from the members'
midpoint is a fault on its machine.
- **Detection:** the slope of a peer's θ over `W_clock`, or my own steering pinned at `S_max` for longer than
  `T_pinned`.
- **Who is at fault:**
  - with three or more members, it's the one outside the midpoint;
  - with two, nobody can tell which, so both are told how far apart they are.
- **What it does:** a `ClockFault` event goes to pe-agree and the app. pe-net doesn't drop the link; what
  follows is pe-agree's (open question N2).
- **This machine's own case:** pe-app measured the WSL2 VM's clock drifting 2-9 % from Windows
  [`crates/pe-app/src/clock.rs` header, `spikes/out/m1/wsl-clock-skew`]. Under the rule, a Windows-WSL session
  on one machine is a clock fault by design.
  - So real-time cross-OS tests run between two machines or on hosted runners.
  - The harness uses virtual time and is unaffected.
  - QUIC itself worked over that link in M0 [V].

### 5.7 What the simulation thread reads

pe-net publishes a small model for the simulation thread to read without a lock: `(host_ref, offset_ref,
slew_rate, epoch, rate)`, swapped atomically. The simulation thread computes `session(now)`, `frame_at(now)` and
`host_time_of(frame)` itself, so asking for the time never crosses a thread. pe-agree's `tick(HostTime)` gets
its frame this way (seam S3).

## 6. The connection lifecycle

### 6.1 The endpoint and its addresses

- **One UDP socket per machine** (one endpoint, @ticket:primordial-engine/domain-browser-one-endpoint-for-every-session-b5;
  `pe_net::mux`), on a fixed port (chosen once, kept in the machine's settings) so that invites stay valid. It is
  dual-stack where the system allows, otherwise one socket per address family. Every connection of every session
  the machine has open shares it (the present domain, any connected in the background, browse connections), and
  simultaneous open needs that: the punch packets leave from the port the peer will answer. So every domain open
  on a machine is reachable at its one port. Each session keeps its own Core, connections and network thread; only
  the socket and its one reader are shared.
- **A session's tag:** each session on the socket has a 4-byte tag, drawn at random (all zeros is reserved and never
  drawn). Every way to name a session carries it: an invite and a reply code (below), the hello (6.3), the welcome's
  member list (6.4), a status card (6.8).
- **Routing** (the mux's reader, `mux::classify`):
  - **A new connection names its session** in the first 4 bytes of the destination connection id its client picks
    (`Cids::initial_dcid_for`), which the client keeps on its Initials until the server answers (RFC 9000 7.2). **A
    tag no session holds is dropped** (@engine-architect): every session on a machine shares its identity key, so a
    stale tag (an ended session, an old Recent row) must never start a handshake with a domain the dialler didn't
    mean. A dialler from before one endpoint draws its id at random, so it gets no answer.
  - **Everything after that** is routed by exact lookup: each session's id generator claims every id it draws
    before quinn sends it, and the session releases them when the connection drains, or at once when none came of
    it (a refused Initial, a Retry). The ids stay random, so migration stays unlinkable (RFC 9000 9.5). An id of a
    live connection is never evicted.
  - **An unknown short-header id** goes to the **default session** (the present one), so quinn's stateless-reset
    rules live in one place; all sessions share one reset key, so that reset is the one the issuing session would
    have sent. With no default session it is dropped.
  - **Status datagrams** (6.8) never reach a session: the mux answers them.
  - **Tag 1** is the standing connections' (6.12): no session draws it, and their own core on the socket has it.
  - **A guest** (`Mux::register_guest`) only dials out: the app's browsing. It has a tag of its own, but no card, and it is
    never the default session. A bad socket is given up without waiting for it (6.12).
  - **This machine's own status queries** (`Mux::asks`) leave from the socket too. A reply goes to whoever sent the query
    with its nonce, once. Any other reply is dropped.
  - **It never broadcasts:** the socket isn't allowed to. It dials addresses that other players name, and one of those
    could be a whole network's. Whoever looks around the local network does so from a socket of its own (app.md 4.3).
  - **The reserved tag 0** is the one tag no session holds that a new connection may name: the machine-wide ask
    (6.10), which goes to the default session, and only with the proof that its dialler knows this machine's key;
    without it, it is dropped.
- **A cap per session** (`L_ids`, 1,024 ids): past it a new connection's Initials to that tag are dropped and
  counted, and existing connections keep working, so a flood of Initials can't grow the table without bound.
- **A Retry under load** (@design-reviewer's lockout M): a session holding half its cap or more answers a new
  connection from an address not yet validated with a QUIC Retry, which keeps no state, so spoofed Initials can't
  fill the cap and lock joins out. A Retry's source id stays routable for `T_retry_hold` (10 s, a round trip and
  more), at most a quarter of the cap at once, oldest released first. **Known limit** (@engine-architect's L1): past
  about 256 Retries a round trip, a held id can be released before its client comes back with the token; the
  client's Initial then reaches another session or nothing, and that dial is refused with code 11 (6.6) or times
  out, and the next dial tries again. The way out, if it is ever needed: the Retry token is sealed with the
  machine's shared token key and holds the original destination id, tag included, so the mux could open it and
  route a retried Initial with no state.
- **An invite's addresses:** every non-loopback, non-link-local interface address (LAN and VPN), with the
  socket's port, plus any the user adds. A reply code carries the joiner's the same way.
- **Formats:** `pe2:` for an invite, `pe2r:` for a reply code (`pe1` before one endpoint, now refused as another
  version's), each naming its session's tag. Both have a version, an expiry, and a checksum
  against typing errors. Both are checked as ASCII before parsing, and any malformed text is an error, never a
  panic (2.5).

### 6.2 Dialling

- **Staggered:** the joiner dials the invite's addresses `T_stagger` apart, all with the pinned key. The first
  handshake confirmed wins, and the rest are closed.
- **The reply code:** after `T_reply` with no answer, the joiner shows one (2.4). When the inviter takes it in,
  both send at once: the inviter's punch packets and its own dial to the joiner's addresses, the joiner's dials
  to the invite's.
- **Two connections at once** [@design-reviewer's Medium 1]: when both sides dial, there are two QUIC
  connections, A's to B and B's to A.
  - Keeping whichever is confirmed first is a local judgement: each side could see a different one first, and
    both would be closed.
  - So both sides keep the connection whose QUIC client has the lower public key (bytes compared), whichever
    finished first, and close the other. Every rendezvous (6.7) uses the same rule.
  - **With the same client** (staggered dials) [@design-reviewer's Medium 2 on v1], the client completes a
    handshake when the server's flight arrives and the server when the client's Finished arrives, so the two
    sides can complete them in opposite orders. Both keep the connection with the lower **duplicate tag**: 16
    bytes of the TLS exporter with the label `pe-net duplicate` and an empty context, which both sides derive
    alike and which differs per connection. With quinn-proto this is rare [V, measured by a Core test]: the
    client closes the duplicate it completes second before its Finished leaves, so the server never completes
    it. The tag keeps the choice from depending on that timing.
  - **A connection a side has already closed** (a refusal, `T_welcome`, a guard) never counts: a new
    connection from the same peer replaces it. Otherwise the new one lost to a dead one about half the time
    and was left neither refused nor welcomed [V `pe-net/tests/thread.rs`: 5 of 16 refusals never reached the
    joiner before this rule, none lost after].
    Nor does it make a dial to that peer redundant: a reply taken while it drains still dials
    (@engine-architect's Low 1) [V `pe-net/tests/core.rs`, red before the rule].
  - The loser is closed with code 0 and the detail `duplicate connection`. A lost connection ends quietly (no
    refusal, no `LinkDown`) only if another connection to the same peer stands in for it: one already holds
    the link, or this one never did and another is live. Otherwise the loss is reported as any loss is,
    whatever the close says [@design-reviewer's Medium on v1b]; a duplicate close is not a refusal only while
    another connection to that peer is still opening.
  - **Every link that was up ends in one `LinkDown`** (1.22), whichever side ended it: also one this side closes (the peer
    left the member list, a refusal, a split, a fault, a stop), for which quinn reports no loss, and one replaced by a
    connection that is lost before it comes up itself. Only a link another connection takes over says nothing. Before
    1.22 the app took such a link for up from then on, and never dialled that player again (6.7) [V `pe-net/tests/core.rs`
    `a_link_this_side_closes_is_told_down_here_too`, `a_link_lost_with_the_connection_that_took_its_place_is_told_down`].

### 6.3 Hello and the connection guards

- **First, the hello:** after the handshake is confirmed, each side's first message, on a control stream, is a
  hello:
  - the protocol version;
  - the engine build id;
  - the digest and time of its physics self-test;
  - from M2, each module's hash;
  - the line it means: the `LineId` of `docs/spec/world-model.md` r9 (called the world id in earlier drafts);
  - the invite id or token;
  - its addresses;
  - whether its clock is ready (5.4);
  - (one endpoint; hello version 2) its own session's tag, and the tag the dialler meant to reach (all zeros: none).
- **Its bounds:** the build id and the token are at most 64 bytes each (`MAX_BUILD`, `MAX_TOKEN`), and a peer
  drops a hello over either as malformed. So this side refuses its own hello where it is built: `Core::new`
  returns `CoreError::Hello`, and pe-app's `bind` returns `NetError::Hello`. Sent, the hello would be dropped on
  every peer and the connection would only time out (@iter-bench's finding, 2026-11-17).
- **The guards, in order, on both sides:** protocol version, build id, self-test digest, line id (R-G1 of
  `docs/spec/divergence.md`).
  - The first difference refuses the connection, with a reason code and the two values, so the joiner is told
    why before it joins (the plan's M1 acceptance).
  - The joiner checks the other side's hello too, and refuses on a mismatch, rather than learning of it only
    from a close [@design-reviewer's Low 4].
- **The session meant** (one endpoint): an acceptor whose own tag isn't the one the dialler's hello meant refuses at
  once with code 11, before any other guard and never admitted: the dial reached another session on that machine's
  socket (a Retry's id released under a flood, 6.1, or a bug). The dialler's app reads it as "try again", not as the
  end of the join.
- **Then admission:** pe-net raises `JoinRequest { peer, hello }`, and the app decides from the agreed governance
  (2.3) by calling `admit(peer, welcome)` or `refuse(peer, reason)`.

### 6.4 The welcome

- **It carries:**
  - the line id;
  - the epoch and the tick rate (5.1);
  - the members, with their keys and last addresses, for 6.7;
  - (one endpoint) the members' session tags as the welcoming member knows them, its own included, which the
    joiner's mesh dials (6.7) name;
  - what pe-agree needs to start the join (pe-agree's to define).
- **The M1 interim** (@coordinator-opus, until pe-agree's join from a cut lands): the joiner becomes
  a member at genesis. The opener starts the session only when it takes the joiner's reply, and the welcome's
  `agree` bytes carry pe-app's genesis record. The welcome's line, like both hellos', is a fixed pre-genesis line,
  since the joiner can't know the session's line before its welcome. The session's own line is the record's,
  which the joiner derives from the record itself, never from the welcome. The joiner also checks the record's
  members, build, pe-agree settings, rate and epoch, and its frame-0 roots, before it builds anything (pe-app's
  `net` and `genesis`).
- **The member list is pinned by the invite** [1.12; replaces "only a hint", @design-reviewer's Low 1 on
  draft 1]. The invite names the epoch it was made in and a hash of that epoch's sorted members (2.2; app.md
  draft 7, 4). pe-app checks the welcome's members against it before it trusts the clock or sends `JoinReady`,
  so a welcome altered on the way, or sent by anyone but the inviter, is caught. The inviter itself makes the
  pin, so it is trusted for the list in M1, as for the world import (agreement.md 8) [@design-reviewer's Low on
  1.12: pe-agree's `Node::join` checks E's certificate against the pinned members, so an inviter that pins
  itself alone would pass]. pe-net takes the list as given: it starts connecting
  (6.7) and converging (5.4) when the welcome arrives. In the M1 interim, the genesis record's check (above)
  plays this part.
- **Until the welcome arrives,** the joiner sends only its hello and clock records (2.3).
- **The exchange** [found building the Core; V `pe-net/tests/core.rs`]: lane traffic is closed both ways until
  it completes. Each side opens so that nothing is sent before the other side takes it in, because QUIC doesn't
  order one stream against another, and a lane message on a stream, once delivered, isn't sent again.
  - **The role** comes from the app (`set_member`), fixed per connection when it is confirmed: a **member** admits
    (raises `JoinRequest`), a **joiner** waits to be welcomed. Never from what the peer sends.
  - **A member opens nothing before its own `admit`** [@design-reviewer's Medium on draft 1.6]. Admission (2.3)
    is the app's decision, so a peer that passes the hello guards (none of them secret) must not get lane
    traffic in or out before it. On `admit`, a member sends the welcome and opens its receive side.
  - **A joiner** that gets a welcome opens both sides and answers with an **up record**, on which the member
    that admitted it opens its send side.
  - **Two members** (6.7) each admit the other. Each opens its send side once it has both admitted and been
    welcomed: a welcome that arrives before its own `admit` is held. No up record is sent.
  - **A welcome that overtakes the peer's hello** is held until the hello arrives.
  - **The link is Up** when both sides are open. Lane traffic arriving at a side that is still closed is a
    protocol fault (code 6), since no correct peer sends it.
  - **`T_welcome`** [@design-reviewer's Low 1]: a connection not Up within `T_welcome` of confirmation is
    closed: with code 8 by a member whose app hasn't decided, with code 5 by a side still waiting to be
    admitted. Keep-alive PINGs (6.5) would otherwise keep it open for good. It covers only the way to the
    first Up: a link that later goes Degraded is not closed by it [@design-reviewer's High on v1].
- **What each side may receive** [@design-reviewer's Low 2]. Anything else is a protocol fault (code 6):

  | Record | A member may take it | A joiner may take it |
  |---|---|---|
  | hello | once, first | once, first |
  | welcome | once, after the hello; held until its own `admit` | once, after the hello |
  | up record | once, after its own `admit`, and only if it hasn't had the peer's welcome (joiners never send welcomes) | never |
  | lane traffic | once its receive side is open (its `admit`) | once its receive side is open (the welcome) |

### 6.5 Link states

- **The states:** Connecting, Confirmed (handshake confirmed), Welcomed, Up, Degraded (nothing heard for
  `T_degraded`), Down (idle for `T_idle`, or closed). A connection that is closed and drains says none of these: another one may have taken its place (6.2),
  and that one's state counts.
- **Keep-alive:** a QUIC PING after `T_keepalive` with nothing received [S quinn-proto: the timer restarts on
  each packet received, not sent]. In an outage it is the probe of a link with nothing else to send.
- **The outage probe** (@ticket:primordial-engine/pe-net-recover-within-1-s-after-a-link-outage-qu,
  `pe_net::outage`): quinn's probe timeout doubles with each probe and resets only when an ACK of its own packets
  arrives, and while nothing is acknowledged the bytes in flight stay at the congestion window, which holds every
  packet but those probes [S quinn-proto 0.11.19, @fable-reviewer]. So after an outage of L a side could wait up
  to about L more for its next probe, and each direction waits for its own: a 10 s outage left one side dark for
  11.2 s after the link's return and the other for 2.7 s [V `pe-net/tests/core.rs`
  `quinn_s_plain_backoff_leaves_a_dark_tail_after_an_outage`; on two machines @engine-architect's K8 saw 14.9 s
  dark with hands still and 23.7 s moving]. pe-net therefore installs its own congestion controller, Cubic
  wrapped:
  - **the trip:** with packets in flight and no acknowledgement for `T_trip` = max(0.3 s, 3 × srtt), the window
    opens until the next acknowledgement, so every packet goes out as it is written. The per-tick traffic and the
    keep-alive PINGs are then the probes, and the first one across the returned link is acknowledged, which
    closes the window again and resets quinn's backoff. The trip is decided on each send, from the `now` quinn
    passes in (deterministic in the harness, 8): the first send after `T_trip` is one of quinn's probes, which go
    out whatever the window;
  - **what it gives:** both sides hear each other again within one network delay of the link's return, after
    0.5, 2.5 and 10 s outages, with hands moving (10 ms on a 10 ms one-way link) or still (32-128 ms, through the
    PINGs) [V `pe-net/tests/core.rs` `after_an_outage_both_sides_hear_each_other_within_a_second`]. The missed
    Actions follow within about a round trip once the lanes' backoff resets (3.3);
  - **a silent link sends no Repair, Bulk, rides or voice (3.7):** while nothing has been heard for `T_trip`,
    whatever the budget says, so the open window carries only Protocol, Action, Pose and PINGs into a link that may
    be gone (@fable-reviewer's rule). It waits the same `T_trip` as the trip, so an idle link on a long path, which hears
    the other side only every keep-alive or so, isn't silent between them [V `pe-net/tests/core.rs`
    `an_idle_link_on_a_long_path_is_never_silent`]. A 256 KiB Repair queued 1 s into a 5 s outage adds nothing to
    the bytes sent into it, and arrives once the link is back; without the rule it added 67 KB in 4 s [V
    `pe-net/tests/core.rs` `an_open_window_carries_no_repair_into_an_outage`]. After an outage quinn's window
    collapses to its minimum and Repair regrows with it;
  - **the costs:** a real stall with no acknowledgement for `T_trip` (a queue deeper than about 3 RTTs) trips it
    too, and the link sends into that queue until an acknowledgement comes back; the budget (4.2) still bounds
    what pe-net hands quinn, since it reads the inner window. Stream bytes already inside quinn when the silence
    began (Repair or Bulk written before it) can still go out into the outage when the window opens, at most
    `W_send` (64 KiB) once per outage (@design-reviewer's N1), since the stream window is never more than that past `cwnd` (4.2). And an outage longer than `T_idle` sends the
    per-tick traffic into a dead path all the way to the close: about 25 kB/s per peer at 60 Hz with hands
    moving [V, the test above: 98 kB in 4 s];
  - **the fallback**, if two machines show the probe isn't enough: a vendored quinn-proto with the probe wait
    capped (a `TransportConfig` setting, off by default), not a redial (@coordinator-opus's ruling).
- **Outages** (@coordinator-opus): a link silent for less than `T_idle` resumes on the same connection,
  and the reliable lanes resend what it missed (3.2), within about a round trip of the link's return:
  the outage probe keeps both sides probing (below), and the first acknowledgement resets the lanes' backoff (3.3). A
  longer silence closes it, and a member's link is then redialled (below). `T_idle` stays 30 s, a stated setting
  (`T_IDLE_M1`) rather than QUIC's usual few seconds: an outage under it costs no handshake and loses nothing in
  flight. Nothing else in pe-net gives up sooner: `T_degraded` only reports, `T_welcome` applies before the link
  is first Up, the clock drops samples older than `W_clock` (30 s) and then holds its offset, and the lanes resend
  without a limit while the connection stands.
- **The redial** (M2, @ticket:primordial-engine/pe-net-pe-app-redial-a-member-s-link-after-an-ou; @coordinator-opus's option (b)): a member's link that closed for silence is dialled again, so an outage longer than
  `T_idle` no longer ends the session while both processes run. Neither member left, so agreement needs no return:
  each node still holds its chain and its votes, and goes on over the new connection as after a short outage. What
  the old connection's lanes still held is lost with it; pe-agree asks again for what it misses, as it does after
  any loss (agreement.md 4, "Catching up after an outage": timeouts re-sent each period, heads in votes and
  timeouts, block and entry fetches).
  - **When:** the link was Up (or Degraded) to a key the app names a member (`set_clock_members`), this side is a
    member, and it closed for silence: QUIC's idle timeout or a stateless reset, or a peer's `duplicate connection`
    close of the only connection (the peer holds another, which comes up or is lost in turn). Any other close (`Left`
    from a peer that stopped, a refusal, a fault) means it, and is never redialled. pe-net reports
    `Lifecycle::Redialling { peer, until }`, `until` being none by default.
  - **How:** both sides dial the peer's last addresses (those its hello listed, and where its packets came from) with
    no token, at once and then `T_redial_first` doubling up to `T_redial_max` apart (0.5, 1, 2, 4, 4 s...),
    and from `T_redial_slow_after` (5 min) on up to `T_redial_slow` (15 s): no longer, since routers often forget a UDP
    mapping after about 30 s and two members behind them meet only while both dial [I]. Each
    attempt still connecting when the next is due is closed, so a handshake's own Initial backoff into a dead path never
    sets the pace. While a connection to the peer is confirmed and awaiting its welcome, no new attempt starts. Both
    sides dialling is also the simultaneous open (2.4); the duplicate rule (6.2) keeps one of the connections.
  - **Back at another address** (M3 A8, 1b; @shader-lang): a machine that slept or changed networks. The first member it
    reaches introduces it to the others (6.7), and a redial of it takes the record's addresses, ahead of the old ones, at
    most 16 in all, with its next attempt at once, though at most one such in `T_redial_first` [V
    `a_redial_takes_the_address_a_member_introduces_the_peer_at`]. Not from a record at another session's tag: that is
    another game of the player's, which the redial isn't for [V `a_redial_takes_no_address_of_another_session`].
  - **The other end:** both are members, so each raises `JoinRequest` and each admits the other (6.4's two members);
    pe-app's hook welcomes a member's new connection (app.md 4). One side may still hold the old link, quiet, when the
    other's attempt arrives: its first packet on the old connection reaches a side that no longer knows it, which
    answers with a stateless reset, so it closes at once rather than at its own `T_idle` [V `pe-net/tests/core.rs`
    `a_one_way_outage_past_t_idle_comes_back_within_a_second`: up within 0.1-0.2 s of the return, for either side].
  - **Its end:** a `LinkUp` to the peer ends it. Otherwise it goes on for as long as the app names the peer a member (M3 A8,
    piece 1b), so a kick or a leave ends it. A test may set `T_redial`, past which it ends, reported
    `Lifecycle::Lost { peer }`, as is a member's link that closed any other way. So is a redial the peer refuses (a close that isn't a duplicate):
    its app no longer takes this key. Not `Overloaded`: the peer's app didn't decide within `T_welcome`, as when it is
    busy catching up after the outage, so the redial carries on at its next gap (@chunks-reviewer's Low on 540eaacf;
    `a_redial_carries_on_past_the_peer_s_overloaded_close`). With several addresses, one attempt's refusal ends it
    only once no other attempt to that peer is live. A key no longer a member (`set_clock_members`) is dropped, unreported, and an
    endpoint that stops ends them all. Ending one closes its attempts still connecting.
  - **What it costs:** a handful of Initial packets per attempt, about 3 kB/s per side and peer address [V, the test
    below: 42.5 kB from both sides in 7 s of redial at the test's 2 s cap], against about 25 kB/s for a link inside `T_idle` with
    hands moving (above). From 5 min on it is about 0.9 kB/s per side and address [V,
    `a_member_dark_for_ten_minutes_is_still_redialled_and_comes_back`]: with four addresses a peer, about 4 kB/s for one
    dark member, and 26 kB/s for the last of eight, dialling seven [I, arithmetic]. Once the path is back, the next attempt is at most `T_redial_max` away (after 5 min, `T_redial_slow`), then a round trip
    and the welcomes [V, the test below: up 0.58 s after the return].
  - **How long, measured** [V, pe-app's `a_blackout_past_t_idle_is_redialled_and_every_entry_becomes_final` on
    loopback, release, `t_idle` 3 s, both machines' hands moving (120 entries a second each), its measurement mode
    `PE_REDIAL_BLACKOUT_S` for the longer ones]. Finality resumed 1.1-1.9 s after the path's return at every length.
    The whole backlog became final 2.7 s after an 8 s blackout, 7.9 s after 30 s, 15.1 s after 60 s and 29.2 s after
    120 s. After 290 s it hadn't, 400 s after the return: the redial and the new cuts work, but some of the
    outage's entries stay unfinal, for a reason in agreement or the replica not yet found. So `T_redial` was 90 s,
    2 min dark in all. Those figures are the vote's, which M2 F6 removed; the redial has had no end since M3 A8 (1b),
    on the drain measured again at 10 and 30 min dark (pe-app's sim.rs, `long_absence`). Past 120 s of this test's entries
    pe-api no longer remembers an edit's fate (its `CAPACITY`, 10,000 entries), though the edit is final.
  - **Not covered:** a process that restarted (`Rechain`, agreement.md 8): its peers' attempts reach a new session or
    nothing. At n >= 3 a member away longer than the others' kept window (256 blocks, about 25 s of cuts) needs an
    import to catch up (agreement.md 9), not built.
  - Tests (`pe-net/tests/core.rs`): `a_member_s_link_closed_by_silence_is_redialled_and_comes_back_up`, the one-way
    case above, `a_redial_gives_up_after_its_window_and_reports_the_link_lost`,
    `a_closed_link_is_lost_at_once_and_never_redialled`, `a_peer_that_refuses_a_redial_ends_it`,
    `a_non_member_s_link_is_not_redialled`. pe-app's loopback test of a blackout past `T_idle` is app.md 4's.
- **Stopping:** an endpoint that stops (its thread told to stop, or its handle dropped, as pe-app's session drops
  its transport) first closes every connection with code 0 (`Left`, 6.6) and sends the closes. Its peers see the
  link go Down at once instead of after `T_idle` [V `pe-net/tests/thread.rs`: within microseconds on loopback,
  for a stop and for a drop; before 1.11 neither closed, and the first two-machine run's opener waited out
  `T_idle`]. Dropping the handle waits for the thread to send them. Best effort: each close is sent once and
  nobody remains to retransmit it, so if it is lost the peer falls back to `T_idle`.
- **Address changes:** QUIC connection migration is on. A peer's new address is used only after QUIC's path
  validation, so a forged source address can't redirect a link.

**Another game of a member's** (M3 A8, 1i; @shader-lang). A member whose game closed can dial from a new one while this
side's link to the old one still stands or is being redialled.
- **Which game** a connection comes from is its hello's session tag against the one known as the member's (`Core::games`:
  from the hello it was admitted on or admitted me on, or the welcome I joined by). `NetEvent::JoinRequest` says it: the
  same, another, or unknown. A refused or undecided hello never changes what is known, nor does an introduction, which a
  member could make up; `Command::AdoptGame` does, once the session agreed that the player came back.
- **It waits beside the known game's link.** With an established link, a new connection's contest (6.2) waits for its
  hello. The same game contests as ever, the rule being the same at both ends whenever each runs it. Another game's stands
  apart until the app admits it; then the old link closes (`LinkDown` if it was up), its redial ends, and what was kept
  for it is dropped and counted. Refused, it leaves the old link and its redial as they were.
- **Nothing meant for the old game reaches the new one:** what a lost link owed moves to a new connection only once its
  hello shows the same game, and what is sent meanwhile waits behind it.
- **An introduction of another game** is kept, not dialled, and dialled once that game is adopted: a router may let in
  only replies, and no introduction is repeated. If the player leaves the member list first, the known game ends, and the
  introduced one is dialled, by its tag and where it was introduced, once the player is back on the list (1.21): a member
  that was out of touch hears of the new game before it learns that the player left and was let in again. An
  introduction that comes between the two is kept for that dial as well [V:
  `a_player_let_in_again_is_dialled_at_the_game_it_was_introduced_with`].

[V: `a_new_game_waits_beside_the_old_one_s_link_and_takes_its_place_once_admitted` and the five rows after it.]

### 6.6 Close reasons

These are the application error codes on a QUIC close. The joiner's app shows the reason.

| Code | Reason |
|---|---|
| 0 | left |
| 1 | different protocol version |
| 2 | different engine build |
| 3 | different physics self-test |
| 4 | another line (`LineId`) |
| 5 | not admitted (not a member, banned, or a bad invite token) |
| 6 | protocol fault (bad bytes; the event names the peer) |
| 7 | clock fault (5.6) |
| 8 | overloaded |
| 9 | removed from this session (M2 F6; below) |
| 10 | this session split from yours (the split-on-proof item; below) |
| 11 | another session (one endpoint): the dial reached another session on that machine's socket than the one its hello meant (6.3); the dialler tries again |

**Code 9, removed** (M2 F6). The app's member list is the present set, the keys whose membership is open in this
member's fold. A key that leaves it is removed: every connection to it, live or connecting, closes with code 9 and
the detail "removed from this session", which its machine shows; nothing redials or dials it, and a rendezvous
naming it starts no dial. While it is removed, its session handshakes (a hello with no invite token: a redial, a
mesh dial) are refused with code 9 before the app hears of them. **Removal is not a ban:** a hello that carries an
invite's token asks to join and goes to the join rule as a newcomer's does; bans are the world's access list, which
the join rule applies. A removed key back on the list (a kick that loses its effect, or its new `Admit`) is no
longer refused, and is dialled at once from its last known addresses, with no backoff left over, unless a
connection or dial already covers it. A rejoiner's mesh dial can reach a member whose list doesn't hold its new
`Admit` yet and be refused with code 9; as with a mesh refusal before a member knows of a join (6.7), that member
dials it once the `Admit` reaches its list, and the rejoiner's app reads such a refusal from anyone but its inviter
as "not yet". (pe-net `presence.rs`, `Core::set_clock_members`.)

**Code 10, split** (the split-on-proof item; app.md, "The split on proof"). The app tells pe-net that the session split
from a key (`Command::Split`, `Core::split`): every connection to it, live or connecting, a join's included, closes
with code 10 and the detail "this session split from yours"; its redial and queued dials end; and for as long as the
endpoint runs every handshake of that key is refused with code 10, a hello with an invite's token included, and
nothing dials it, even if it is named on the member list again. Unlike a removal it is sticky: the way back is a new
session. A peer's close with code 10 of a link that was up reaches the app as a refusal (`Refused`, not by me), which
the other side of a 2-player split reads to split in turn. (pe-net `presence.rs` `Presence::split`.)

### 6.7 Connecting to the other members

- **The mesh:** after its welcome, a joiner connects to every member in the welcome's list. One connection per
  peer pair (plan; file 11).
- **The rendezvous:** a member already connected to both sends each side a rendezvous record (the other's key, its
  session's tag and its addresses), and both send at once (2.4). The tag (1.20; all zeros: not known) is what makes the
  addresses reachable: a machine's socket drops a dial that names no session (6.1). It never replaces the tag of a peer
  this machine is connected to or redialling, which that peer's own hello named. At most 256 tags are kept: past
  that, those of keys that are nobody here go first. Only members of one build meet (6.3),
  so the record's new field needs no version.
- **Who may send one** [@design-reviewer's Medium 1 on v1]: a rendezvous starts dials to addresses a peer
  names, so it is taken only from a member, once the link is Up. A peer is a member if it welcomed me (only
  members send welcomes) or the app's member list names it. On a joiner, one from anyone else is a protocol fault
  (code 6). On a member (1.16, @shader-lang), one from a peer it admitted that its list doesn't name yet is dropped
  and counted (`rendezvous_dropped`), not a fault: machines apply an epoch switch at different times, so it may be a
  member whose switch this one hasn't applied, and a fault would close a real member's link. Dropped records
  still count toward `R_rdv` below, so such a peer can't send them without limit.
  Between two members, the one that admits second is up at once, and its records can overtake its welcome: the other
  holds them, at most `R_rdv`, and takes them once the welcome is in (1.20, @shader-lang) [V:
  `an_introduction_that_overtakes_the_welcome_is_no_fault`].
- **Its bounds,** so a member can't turn others into amplifiers:
  - one dial per address of a key: a key I'm connected to is skipped, and so is an address I'm already dialling it
    at (two members may introduce the same pair, so this is not a fault). The other addresses are dialled beside those
    under way: a joiner is always dialling the ones its welcome lists when the introduction arrives, and those are
    often only the member's addresses at home, while the introduction names the one that works [V:
    `a_joiner_takes_an_introduction_while_it_dials_the_member_s_listed_address`];
  - a record's dials (addresses) are taken only while fewer than `N_rdv_dials` mesh and rendezvous dials are queued or
    under way; past that, the rest of a record is dropped. The mesh's own dials count but aren't held to it: a joining
    machine dials the members it has no link to, for a minute, at what its welcome lists and where they were
    introduced, the newest 16 of those per member;
  - more than `R_rdv` records from one peer within `T_rdv` is a protocol fault, dropped ones included.
  - These bound the harm but don't remove it: a member can still fill the shared dial budget with dead
    addresses for made-up keys every `T_rdv`, delaying real introductions. Members are trusted in M1; M3
    revisits this with relaying [@design-reviewer, Low on v1b].
- **Each of these connections** has its own hello, guards and welcome, judged from the agreed governance (2.3).
- **A joiner's other members** (1.16, joins at n >= 3; @ticket:primordial-engine/pe-app-pe-net-joins-at-n-3-every-member-accepts-a).
  A joiner isn't a member until its `Admit` is final, and its clock has to be ready before that (5.4), on samples
  from the welcome's members. So every member takes its dial before agreement names it, on its inviter's word:
  - **The word is the rendezvous.** The inviter introduces the joiner to its other Up peers once the joiner's
    link is Up, which needs the inviter's own admission. On a member, pe-net reports each record that names a key
    its member list doesn't (`Lifecycle::Introduced { by, peer }`), also when that connection is already there.
  - **The joiner dials first, usually.** It dials the welcome's members as the welcome arrives, a round trip
    before the inviter's record reaches them. So a member holds a non-member's dial that carries no invite token
    undecided for `HOLD` (5 s, under `T_welcome`), and admits it, with its own welcome, once a member that is an
    admin of the agreed world has introduced that key. Otherwise it refuses it, "not admitted", as before. An
    introduction by anyone else is ignored and logged.
  - **An introduction the member can't judge yet waits** (1.19). A member that has just joined has no agreed world
    until its first verified cut, so it can't tell whether the introducer is an admin. Before 1.19 it ignored the
    record as if the introducer weren't one; under load, a fourth player's introduction met the third player in that
    state, and their link never came up (tier 2's unix runs of pe-app's four-player test). It now keeps the record,
    at most `MAX_HELD` (64), each for `PENDING`, and judges it again each tick. A record from a non-member is still
    ignored at once.
  - **A held dial whose key has become a member is taken** (1.19): agreement admitted it, whatever became of its
    introduction. It is welcomed as a member's reconnection is.
  - **A new member dials any member it is missing** (1.19; 5.4's "the joiner connects to any it was missing"). For
    `MESH_FOR` (60 s) from when its own fold first names members, however long its import took, and every `MESH_GAP`
    (2 s), it dials each member on its list whose link
    hasn't come up, with no token, as the welcome's dials are (pe-net's `Command::Connect`), at the addresses it lists and
    at those it was introduced at while this machine joined. pe-net skips a member
    whose connection is live or held, and each address at which it is being dialled already, but not the others: one that
    answers nobody is dialled for `T_idle` (30 s) [V: `a_dial_that_nobody_answers_holds_up_none_at_the_other_addresses`]. This covers a first dial refused before that member knew of
    the join: its hold ran out first. The member then takes it as a member's dial, or holds it until it is one.
  - **Every member keeps dialling a present member it has no link to** (1.21), for as long as the session runs: once it
    has been without one for `UNLINKED_GAP` (15 s), and again each such gap. The redial (6.5) covers a link that dropped,
    and pe-net skips these dials while an attempt of its own is out. They cover the links it doesn't: one that never came
    up, since the other was out of touch for all of `MESH_FOR`, or refused each dial in it, and one the redial gave up.
    Such a pair could be without a direct link until the session's end: the introduction by a member that reaches both
    starts one dial each, and no more. Both sides dial: behind routers, two may meet only so [V: pe-app's
    `a_present_member_without_a_link_is_dialled_for_as_long_as_the_session_runs`].
    They go to where the member was last introduced and to what it lists (1.22), so one who left and came back from
    elsewhere is found: pe-net reports a record that names a member too (`Lifecycle::Whereabouts { peer, addrs }`, which
    lets nobody in), and pe-app keeps the newest 16 addresses of each member, and of whoever was just let in [V: pe-app's
    `a_player_who_came_back_from_elsewhere_is_dialled_where_it_is_now`].
  - **Before the first image**, the joiner retries missing links to the keys in its checked welcome.
    An early dial can expire before the other member sees the admission. Once both ends must welcome (6.4),
    the joiner reciprocates only on a live outgoing dial pinned to such a key, excluding itself and the
    development key, with both hello tokens empty. This opens transport only. An introduction from such a peer
    waits in the same bounded queue for the fold to establish membership and admin rights. The exception ends
    permanently with the first nonempty present set, import, failure or cancellation.
  - **It is a link, not a membership.** The joiner stays off the member's clock list (5.3), so the member's
    midpoint never counts it, and it takes no rendezvous from it. Both come from the member list, which changes at
    the epoch switch: from 1.16 every member gives pe-net the new epoch's members then (`set_clock_members`), not only
    the inviter. A joiner admitted this way that is still not a member `PENDING` (180 s, 6 of pe-app's `T_join`)
    later has its link closed, so a failed join leaves no links behind.
  - **Joiners let in together** (1.20, batch joins). Two joiners welcomed side by side are in neither one's welcome, so
    each learns of the other, and where it is, only from a member's rendezvous. pe-net reports those to a joiner too
    (`Lifecycle::Introduced { by, peer, addrs }`, from the member that welcomed it), and pe-app keeps the addresses, for
    at most `MAX_HELD` (64) keys and as long as its mesh runs, which outlasts any import [V: pe-app's
    `two_joiners_link_though_one_s_import_outlasts_the_mesh`]. Once a joiner's own fold has the other among the members,
    its address joins the book, and the mesh above dials it. An introduction opens no membership: the dial is pinned to
    the key, and only a key the fold names is dialled. pe-net's own dial on the record may connect two joiners while
    both still join, when neither may welcome the other: `Core::set_member` then makes that connection a member's and
    offers its hello to the app, which decides like for any other [V: pe-net's
    `two_joiners_let_in_together_link_up_once_they_are_members`]. The clock's ready-clock rule holds (5.4): a joiner's clock counts
    its welcome's members, never another joiner [V: pe-app's
    `two_players_join_at_once_through_two_members_and_both_get_in`, their link; pe-net's
    `a_third_member_is_met_through_a_rendezvous`].
- **M3** adds relaying through members, and hole punching through NATs.

### 6.8 The status query (M2: join by address)

A Minecraft-style ping (M2, @ticket:primordial-engine/m2-tracks-e-f-status-query-join-by-address-visib): a session
that is visible to others (app.md, LAN or Internet) answers a small UDP query with its **status card**, so a player
can see a domain and join it by its address alone. The card is pe-net-crypto's, signed by the opener, and opaque to
pe-net; what it says and who may join are the app's. Built in `pe_net::status` and the Core [V
`pe-net/tests/status.rs`].
- **The same socket as QUIC** (@coordinator-opus's B1): one port to type and one firewall rule, and a
  LAN broadcast reaches the session's own port. A status datagram starts with an 8-byte prefix, ` PEstat?` for a
  query and ` PEstat!` for a reply, then a version byte (2 since one endpoint) and an 8-byte nonce. A query then
  names a session's tag (all zeros: none); a reply carries its also-here list (below), then the card.
  - Its first byte is 0, so QUIC's fixed bit (0x40) is clear. pe-net turns quinn's fixed-bit greasing off
    (`EndpointConfig::grease_quic_bit(false)`; on by default in quinn-proto 0.11 [S]), so no QUIC packet to or from
    a pe-net endpoint has that bit clear, and the prefix's other 7 bytes make a stray match negligible anyway.
  - The Core reads every datagram with the prefix itself and never hands one to quinn, which could read it as a
    short-header packet and answer with a stateless reset.
- **No amplification:** a query is padded to at least `L_status_query` (1,200 B, as a QUIC Initial) and a shorter one
  is dropped; a reply is the prefix, the version, the nonce and a card of at most `L_card` (1,100 B), so it is always
  smaller than the query. Replies are limited to `R_status_src` per window to one source prefix (an IPv4 /24, an IPv6
  /48; IPv4-mapped counted as IPv4) and `R_status` in all, per `T_status`, the total counted apart for LAN and VPN
  sources and for the rest, so a scanner on the Internet can't use up a LAN's (@design-reviewer's L3 on 387d0ab1). The
  Core's `StatusCounts` count what was answered, limited and dropped.
- **Only the sources the visibility takes** (@design-reviewer's H1 on 387d0ab1): the app sets the card with its
  visibility, and a LAN session answers only queries from LAN and VPN addresses (`Visibility::admits`: RFC 1918,
  link-local, loopback, RFC 6598's CGNAT block (Tailscale's), fe80::/10, fc00::/7, IPv4-mapped as IPv4); any other is dropped. Otherwise a
  LAN session reachable from outside (a forwarded port, a global IPv6 address) would hand any scanner its card, ticket
  included. A spoofed LAN source gains nothing: the reply goes to that source, not to the sender.
  A domain that isn't joinable but is browsable (app.md 4.3, Q6) answers the same sources, with a card that carries no
  ticket, pin or players: the network level bounds joins and browsing alike (the user's 12-16 ruling).
- **The joiner's address** (@design-reviewer's M1 on 387d0ab1): `NetEvent::JoinRequest` names `from`, the address the
  connection's handshake completed from, which QUIC validated (the peer answered there), while the connection is still
  on it; `None` once it has moved. quinn takes a migration to a new address before it validates it [S quinn-proto
  0.11.19 connection/mod.rs], so the current remote address could name a LAN address nobody proved. The app judges a
  join by address's visibility by `from`, and `None` as no address at all.
- **The nonce** is the asker's, from the OS's randomness, and the reply echoes it: the asker matches a reply to its
  query and times it (the ping), and an off-path sender can't answer a query it didn't see. `status::Asker` keeps the
  queries waiting (`T_status_wait`): one reply to a query sent to one address, one from each host to a broadcast.
- **Unset, nothing answers** (@coordinator-opus's B7): with no card set (a session neither joinable nor browsable),
  every query is dropped without a reply. A QUIC Initial still draws a handshake from any listening endpoint, so this
  hides a session from the status scan only, not the port.
- **The card changes** whenever the app sets another (`Core::set_status`, the thread's `Command::SetStatus`); a card
  over `L_card` is refused and the previous one stays.
- **The asker's socket** is the app's choice, and it needs no session: pe-app asks from the machine's one socket (6.1), so
  that a machine behind a router can be asked over a standing connection's way back (6.12; app.md).
- **Several domains on one socket** (one endpoint, 6.1; the user's ruling of 2026-12-16 on one endpoint, option "a"): the mux answers every
  status query from its table of the sessions' cards, each under its own session's visibility, under one limiter for
  the socket (`mux::answer`). A **tagless** query gets the present domain's card if it answers this source, else the
  oldest open domain's that does, with the **also-here list**: the tags of the others that answer this source, at
  most `L_also` (4). A **tagged** query gets that session's card alone, or nothing. The asker sends a tagged query for
  each tag on the list (@engine-architect: chosen over one padded "all" query, so a reply stays one card and smaller
  than its query), and every domain open on the machine shows as a row of its own under its own settings. A card is
  the same bytes whichever query brought it. A Core on a socket of its own (pe-net's tests, a browse dialler)
  answers by the same rule over its one card.
- **The card (v4)** names its own session's tag and, when the machine's player is present in another of its
  sessions, that session's tag ("Present at": a join asked of this card follows the player there by a tagged query,
  while the same key answers). A card without a tag is an older build's, which can't be dialled.

### 6.9 The browse connection (M2, Q6)

A player who isn't a member lists a browsable domain's top-level objects and copies one out, without joining (app.md
4.3; design api-eng/q6/design.md). pe-net carries it; what is listed and copied, and who may have it, are the app's.
Built in `pe_net::browse` and the Core [V `pe-net/tests/browse.rs`].
- **Same socket, its own ALPN.** The member's endpoint and port take it, so every address a browser knows works: card
  rows, Recent, a typed address. On a machine's one socket (6.1) a browse names the browsed session's tag, the one
  its card carries. The server offers `pe/1` and, only while the app
  says browsable (`Core::set_browsable`, the thread's `Command::SetBrowsable`), `pe-browse/1`. The Core builds both
  server configs once, sharing one transport config and one token key, and swaps them, so member links and tokens
  carry on untouched [V: off and on with a member link up, no close and no reconnect]. A machine that isn't browsable
  fails a browse handshake on ALPN, as one without the feature does, so it gives nothing away; turning it off closes
  every browse connection it serves.
- **The reach is the Core's:** the browse ALPN goes only to sources the network level admits, the visibility of the
  status card the app sets while the domain is joinable or browsable (6.8; app.md 4.3), and none without a card.
  quinn accepts any other source with the server config that lacks it, so its browse fails on ALPN as at a machine that
  isn't browsable, learns nothing, and takes no slot, while a member's handshake from it goes on to the app's join rule
  [V]. The hand-over checks again (the level can change mid-handshake), and a card set at a narrower level closes the
  browse connections from sources it no longer admits [V].
- **Both sides keep their raw-public-key TLS.** The dialler pins the key from the card or address book
  (`Core::dial_browse`), so a browse can't be answered by a stranger [V]. The server learns the requester's key, which
  the app uses for the owner's exemption and its log, never for limits.
- **Never a peer.** The Core accepts on the Initial, before TLS has picked an ALPN, so a browse handshake starts in the
  connection map like any other; when it completes with `pe-browse/1` it moves to a map of its own, with none of a
  member link's hello, lanes, budget or clock, so no peer path reaches it [V: no join request, link or lane traffic].
  A dialler's browse connection is in that map from the start. Its news comes as `Lifecycle::Browse`: `Open` (a dial is
  up), `Request` (with the requester's key and address), `Reply`, and `Closed` (once per connection).
- **Uni streams both ways,** under the members' transport config: a request on a stream from the dialler, its reply on
  one from the server, one message at a time each way.
- **A request** is at most `L_browse_req` (256 B): the version (1), the build id (as the hello's, `MAX_BUILD`), the
  line the requester means (the card's), a request id, and `List` or `Object(id)`. Anything past its fields, another
  version or kind, or a second request before the reply is a fault (code 6) and closes the connection.
- **A reply** starts with its kind, the request id and its declared length, checked against the kind's bound before a
  byte more is read: a `List` at most `L_browse_list` (at most `N_browse_list` roots), an `Object` (the copy's
  `Content::encode`, opaque to pe-net) at most `L_browse_copy`, a refusal one byte (`Unavailable`, `Protected`,
  `Unknown`, `TooLarge`, `Busy`, `Files`, `NotHere`). Then exactly that many bytes: an oversized declared length, a short stream, bytes
  left over, a count over the cap, unknown flags, or a reply to nothing asked is a fault [V, a row each]. A list's root
  is its id, its name (at most 128 B), its map place in whole centimetres, its glyph, and flags: protected, placeable, and holding a file.
  A reply the app builds over its bound goes as `TooLarge`.
- **Limits bind by source address,** since keys are free: at most `N_browse` connections served at once and
  `N_browse_src` from one source (an IPv4 address, an IPv6 /64; IPv4-mapped as IPv4). Past them the connection closes
  with code `Overloaded`, detail "browse busy", and the app hears nothing [V]. `R_browse_list` `List` requests a second
  per connection, and `L_browse_min` copy bytes a minute per source; past them the Core answers `Busy` itself [V]. The
  copy budget is checked when a request arrives and counted when it is answered, so a source just under it can still
  take one more copy on each of its connections: at most `L_browse_min` + `N_browse_src` x `L_browse_copy` a minute. A
  connection still handshaking can't be told from a join, which is the cost joins carry today.
- **Its own timers,** enforced by the Core (the transport config's `T_idle` is the members'):
  - `T_browse_idle`: nothing moved, either way, for that long. Every chunk read or written counts, so a reply still
    arriving never idles out, and one that stops moving is cut [V].
  - `T_browse_life` binds between replies (@engine-architect): past it a request is answered `Busy` and the connection
    closes once nothing is under way, but a reply under way, until the peer has acknowledged it whole, finishes [V].
  - `T_browse_hard` (15 minutes): no browse connection outlives it, a reply under way included, so a reader that opens
    its flow-control window a little at a time can't hold a slot without limit (both reviewers' Low) [V]. A copy that
    can't finish within it, on a pathological link, fails "browse hard end"; a placeable copy is about 1 MiB at most.
- **The gate:** a server's reply sends under 4.5.
- **Reach:** a browse dials the card's or a typed address directly, as a join does; rendezvous (6.7) is the members'
  only. A member behind a NAT that blocks unsolicited QUIC can't be browsed, as it can't be joined.

### 6.10 The machine-wide ask (the Private item)

A domain can be **Private** (app.md 4.3; @ticket:primordial-engine/domain-setting-private-invite-only-an-invited-pl):
only its invited players and its members find, join or browse it. Its card never answers a status query: not a
broadcast, a tagless query, an also-here list or a query naming its tag, since a tag is 4 public bytes. An invited
player's machine asks for it instead, over a connection that proves the asker's key. Built in `pe_net::browse` (the
`pe-here/1` kinds), the mux and the Core [V `pe-net/tests/browse.rs`, `tests/thread.rs`].
- **Unlisted cards:** the app sets a Private domain's card with `Core::set_status_listed(card, false)` (the thread's
  `Command::SetStatusListed`). The Core keeps it for the browse reach (6.9), but the mux's table gets none, so no status
  query is answered with it.
- **The ask's connection:** its own ALPN, `pe-here/1`, on the browse connection's machinery (never a peer, limited by
  address, lifetime ends). The client names the **reserved tag 0**, which no session draws, in a first destination id
  that **proves it knows the machine's key** (@design-reviewer's M1; `Cids::initial_dcid_here`): tag 0, 8 random bytes
  `r`, then the first 8 bytes of SHA-256("pe-here/1" ‖ key ‖ r). The mux hands such an Initial to the default
  (present) session (6.1) and drops any other naming tag 0, so a prober with only an address hears nothing: before
  the ask, a machine whose domains are all Private or Closed was silent, and it stays so. A Core on a mux checks the
  proof again (after a Retry, on the original id the token carries) and accepts a proven connection with `pe-here/1`
  alone, always, whatever its domain's settings; it offers that ALPN to no other connection, and a Core on a socket of
  its own takes no ask.
- **One ask per connection** (@engine-architect's M1 and M2): the answer, once acknowledged, closes the connection,
  a second ask on it is a fault, and the client closes it too when the answer arrives. An ask's connection idles out
  after `T_here_idle` (5 s).
- **One request:** `Ask::Here` (request kind 2; its line is all zeros), answered with `Body::Here` (reply kind 4): at
  most `L_here` (8) signed status cards, each at most `L_card`. Anything else on an ask's connection, and an
  `Ask::Here` on a browse connection, is answered `Unavailable` by the Core, and the app hears nothing.
- **The answer is the app's** (pe-app's `Presence::here_for`): the card of every domain on the machine whose own
  settings admit the asker's TLS key from its address. A domain that isn't Private answers any key its network level
  admits from that source; a Private one only its invited keys, its members, its admins (admins are always
  admitted, @coordinator-opus) and, if it is for friends, whom the machine's own player has added (app.md 4.3). Every
  machine answers alike: the same empty list whether it has no Private domain or one the key isn't invited to.
- **Caps** (@engine-architect's), apart from the browse connections': `R_here_conns` (4) at once,
  `R_here_src` (1) from one source address, and `R_here_min` (10) asks a minute from one source address, a refused
  one counted. Past them a connection closes `Overloaded` ("busy"), unheard.
- **Known limits:** the ask proves who is asking, so each machine asked learns that player is online. Anyone who knows
  a player's key can test an address for that player's machine (the only exposure the proof leaves). The proof isn't
  bound to a time, since no shared "now" is assumed: an on-path attacker who sees an ask can replay its first id and
  complete a handshake (it already sees the address). A stale tag (someone once invited keeps a domain's 4 bytes)
  still completes a QUIC handshake, though a join gets the refusal and a browse gets `Unavailable`.

### 6.11 The note (the friends list)

What one player's app tells another's about the two of them, outside the session both are in: pe-app says whether this
player has added the other as a friend (app.md 4.3, "Friends"). It is no session traffic, so no step, vote or record
sees it.
- **One stream** of kind `0x84` on a link that is up: a number (4 bytes, big-endian, counting up from 1 on each
  connection) and at most `L_note` (64) bytes, opaque here. `Core::send_note` sends one, the thread's `Command::Note`;
  the other side raises `Lifecycle::Note`.
- **The last word stands.** Streams aren't ordered, so a note numbered below the newest one taken is dropped. A note
  isn't kept for a link that is down: the app says it again when one comes up.
- **It proves who speaks, not what is true:** the link's key is the speaker's, and what it says is its own word.
- **Bounds:** at most `R_note` (64) from one peer per `T_rdv` (10 s); past them, or a note over its length, the link is
  closed as a fault. One that overtakes the welcome or the up record waits for it, as an introduction does (6.7).
- [V `pe-net/tests/core.rs`, `an_app_tells_the_other_side_s_app_a_note_once_the_link_is_up`,
  `an_overtaken_note_is_dropped_and_too_many_are_a_fault`]

### 6.12 Standing connections (who is online)

One small connection to each player this machine shares a secret with, for as long as both games run, whichever of the
two can be reached (@ticket:primordial-engine/symmetric-player-to-player-connections-one-stand; the user, 2026-12-22:
"make every player's computer act like a miniature server, in a sense, for other player connections"). It is the
machine's and not a session's: `pe_net::standing`, a sans-IO core of its own with a thread, on the machine's one socket
(6.1) under **tag 1**, which no session draws. "Server" is only how it connects: nothing of a session goes over it, and
it decides nothing in one.
- **Who may open one:** a dial's first destination id is tag 1, 8 random bytes `r`, then the first 8 bytes of
  SHA-256("pe-standing/1" ‖ secret ‖ r), where the secret is one the two games share (6.11; app.md 4.3, "Who is
  online"). Any other first packet is dropped before quinn sees it, so nobody else learns that the game runs, not even
  with its key and address. The proof isn't bound to a time: whoever saw an id can replay it and complete a handshake,
  as with the ask (6.10). Both keys are proved in the handshake, and the key must be the secret's.
- **Its own protocol,** ALPN `pe-standing/1`, offered on tag 1 only, so two releases that can't play together may still
  see each other.
- **One stream each way,** as long as the connection, of records: a kind (1 byte), a length (2 bytes, big-endian) and
  that many bytes. An unknown kind is skipped.
  - the **hello** (1), first and once: the game's number (8 bytes, drawn at each start), a flags byte (bit 0: nobody from
    outside its own network has reached this machine since its start), and where it sees the other side (a byte 4 or 6,
    the address, the port);
  - what the **app says** (2), at most `L_say`, opaque here. Only the newest counts; it goes out at most every `T_say`,
    and again on each new connection. What depends on where the player is (the cards, chosen by their address) is said
    for that address only: a connection from another one, or one that moves there, gets the rest without it.
- **The way back.** A home router lets in what comes from an address and port the machine sends to. Everything here uses
  the one socket, so while the connection is up, its keep-alive every `T_standing_ka` holds the way open for any new
  connection from the other side.
- **Looking for someone:** all their addresses at once, at most 6, for at most `T_try`: every 15 s for 2 minutes, then
  after 2 minutes, doubling up to an hour. At most 8 players at once. Losing a link, a new address or secret, and the
  app's `look` start it over. A player without an address is only waited for.
- **Two connections to one player.** Both sides choose the same one: when exactly one of the two hellos says nobody has
  reached that machine, the one that machine dialled, which survives its router giving it another outside port; else the
  one dialled by the lower key. Of two that one side dialled, that side decides, and the other goes by the newer. The
  other one closes only once the chosen one has answered a ping. If it hasn't within `T_probe`, it is dead, and the other
  one stays. So a crash, or a network that changed, costs seconds and not `T_standing_idle`. If the chosen one dies
  between the two sides' pings, one side closes the other one and the other side then the chosen one, and none is left:
  both look again a second later (@shader-lang).
- **Two games under one key** (two PCs, or two copies): the number in the hello tells them apart. The one linked first
  stays, the other is told so and tries again after 2 minutes.
- **The end:** a game that stops says so to everyone. One that crashed counts as there for up to `T_standing_idle`.
- **A socket that has gone bad** (it gives nothing but errors, each at once, for about a second, as when `--listen` names an address a VPN took
  away) is given up when the next session starts and no other is on it (`Mux::retire`), and opened again.
- **What it costs** [I]: an idle one about 7 bytes/s; at most `N_standing` of them.
- **Using the way back:** status queries (6.8), browsing (6.9), the machine-wide ask (6.10) and joining all leave from the
  one socket, so with a connection up each works whichever of the two can be reached. The app asks for a player's card
  where the connection says they are as well as at the address it was given (app.md 4.3, "Who is online"). A run that
  doesn't hold the set port, or an address of the other family, goes from a socket of its own, which only gets to a
  machine that can be reached.

### 6.13 Asking the home's router

A machine asks its home router to let its one UDP port in (the user, 2026-12-22: "Yes, on by default"; `pe_app::router`,
`router::wire`). Three protocols, one after the other, so there is one opening at most: PCP (RFC 6887) and NAT-PMP
(RFC 6886), one small packet each way to port 5351, asked three times in 1.75 s; then UPnP (`WANIPConnection` 1 and 2,
`WANPPPConnection` 1), by a search, a description and requests over the web.
- **What is asked for:** the port to this PC for 2 h, again at half of what is given, and closed at the end of the run. The
  same outside port, or one of the next three if another device at home has it by UPnP; PCP and NAT-PMP name one
  themselves. A router that only makes lasting openings (UPnP's error 725) is asked for one of those.
- **PCP's nonce** is derived from the identity's seed, so a run after a crash takes its opening over, and nobody else can.
- **Hostile answers:** any device at home can send one. Everything goes to the address of the PC's default route and is
  read from there alone; a description or a control address elsewhere is dropped, and no redirect is followed. A web
  answer's header is at most 8 KiB, its body 128 KiB, a value in it 512 bytes; a request takes at most 5 s, one question
  at most 30 s; at most 3 descriptions and 4 services are tried [V: `router::wire::tests`].
- **What the router says is a hint:** its outside address and port are listed among a session's addresses, last, if that can
  be one machine's address on the Internet. A private one means another router comes after it. An opening counts for 2 h at
  most, whatever the router says. Who connects is proved by their key, as everywhere.
- **Only what is free:** UPnP's list is asked who has a port before the port is asked for, and only the error 714 says that
  nobody has. Any other error, or no answer, ends the question there.
- **Local stays local:** what comes from the router's own address counts as the Internet (`status::set_routers`), since some
  routers put it on what they let in. That holds for the whole run, for the last 4 routers it was behind, whether or not an
  opening is known: one made by hand, left by a crash, or whose answer was lost lets people in just the same. So a player
  on the PC that shares its connection with this one counts as from the Internet too. After a change of network it takes
  up to 30 s until the new router is known; until then only an opening made there by hand could let anyone pass for local. A `--headless` run doesn't do this,
  and asks for nothing.
- **Whether it works** can't be known from inside. A player who gets in proves it.

## 7. Threads and the sans-IO core

- **`pe_net::Core`** holds everything above the socket: quinn-proto's endpoint and connections, the lanes, the
  budget, the clock and the lifecycle. It takes time and bytes as inputs and returns bytes and events [I;
  quinn-proto is built this way, S].

```rust
impl Core {
    pub fn new(cfg: Config, identity: Identity, seed: [u8; 32]) -> Self;     // seed: see 8
    pub fn handle_datagram(&mut self, now: HostTime, from: SocketAddr, data: &[u8]);
    pub fn handle_timeout(&mut self, now: HostTime);
    pub fn poll_transmit(&mut self) -> Option<Transmit>;                  // (to, bytes)
    pub fn poll_timeout(&mut self) -> Option<HostTime>;                   // &mut, as quinn-proto's is
    pub fn dial(&mut self, now: HostTime, invite: &Invite);               // the app checks the expiry
    pub fn take_reply(&mut self, now: HostTime, reply: &Reply);
    pub fn admit(&mut self, now: HostTime, peer: PeerId, welcome: &Welcome);
    pub fn refuse(&mut self, now: HostTime, peer: PeerId, reason: Refusal);
    pub fn poll_lifecycle(&mut self) -> Option<Lifecycle>;                // Welcomed, Refused, Fault
    pub fn set_member(&mut self, member: bool);                           // the role of 6.4, per connection
    // plus the Transport methods of 3.1, and the clock model of 5.7
}
```

- **The network thread** owns the socket and a Core. It waits on the socket until `poll_timeout`, feeds what
  arrives, and sends what Core returns. Its time is the app's host clock (S5), passed in [V
  `pe-net/tests/thread.rs`, real UDP on loopback].
  - **Waking it:** the simulation thread's handle queues a command, then sends an empty datagram to the thread's
    socket from a loopback socket of its own. The Core never sees empty datagrams.
  - **No receive timeout on the socket:** a reader thread of its own (`pe-net-rx`, `pe_net::udp::UdpReader`)
    blocks in `recv_from` with no deadline and hands each datagram over a bounded channel (128). The network thread
    waits on that channel until `poll_timeout`, takes what is queued first in each pass, and gives the Core each
    datagram at its receive time (never before the last time the Core was given). On Windows, a receive under
    `SO_RCVTIMEO` that expired as a datagram arrived later wrote its I/O status block into the network thread's
    stack and zeroed a return address's low 32 bits (hosted runs 47136341870, 49478698858, 49487877179) [V dumps,
    standalone repro]. Nothing in the workspace sets a UDP receive timeout (`pe-net/tests/no_socket_timeouts.rs`).
    The reader shares the socket (`Arc`), never a duplicate (`try_clone`). With duplicates, on Windows a stopped
    session's port stayed bound 5-16 ms after the last close and refused an immediate rebind (pe-app's session
    tests, 9 runs in 19; shared, 0 in 8) [V local Windows runs]; that duplication is the cause is [I] (a standalone
    loop didn't reproduce it).
  - **After a send,** the Core's `poll_timeout` is now, so a new message never waits for an unrelated timer.
  - **Link statistics** come back as messages every 100 ms rather than through a shared lock, and the handle's
    `link` returns the latest it has taken in.
  - **The control end:** `NetHandle::control()` splits off a `NetControl` (`Send`) that issues commands (dial,
    admit, refuse, the clock members) and from then on takes the lifecycle's outcomes, on a channel of their own.
    The handle goes into the simulation as its `Transport` (app.md 3), and the app's network code keeps the
    control end inside the simulation's `NetHook`: it sees each join request and link event as the simulation
    drains them from the handle, admits or refuses through the control end, and polls the lifecycle once a
    tick (app.md 3). So admission runs on the simulation thread, next to the agreed governance. Lifecycle
    outcomes aren't ordered relative to the handle's events. With the control end dropped, later outcomes,
    `Fault`s included, are discarded and the thread runs on [V `pe-net/tests/thread.rs`].
  - **A bounded lifecycle backlog:** `Refused` and `Fault` can be caused by anyone who connects, so outcomes
    nobody takes are held up to the queue size beyond the channel. Past that, the oldest `Refused` or `Fault`
    is dropped first, and every drop is counted (`lifecycle_dropped`). `Welcomed` and `ClockReady` happen once
    each per connection, and survive while fewer than the queue size of them are waiting (@design-reviewer)
    [V: 16 refusals, a clock-ready and a welcome, unpolled, with queue 4: 8 kept, the welcome among them, 10
    dropped, on 3 of 3 runs].
- **To and from the simulation thread:** bounded single-producer queues for outgoing `(peer, lane, bytes)` and
  incoming `Received` and events, plus the clock model of 5.7.
  - **`events()` never drops a message.** It drains the whole queue, so the messages it passes wait in the
    handle, in order, and `poll()` serves them first: the reliable lanes deliver each message once
    (@engine-architect's Medium on net/app-net f7d31a31) [V `pe-net/tests/thread.rs`: 50 messages, `events()`
    before every `poll()` round, all 50 once in order].
- **The simulation thread never waits on the network, and its sends are never dropped** (v0.1.3 transport audit,
  L3). A command the full queue can't take waits in the handle's own overflow, in order, behind any already there,
  and goes on the next `send`, `poll` or `events`: a burst or a stalled network thread delays a send. Until then
  a full queue dropped it and raised only `QueueFull`, which nothing handled [V `pe-net/tests/thread.rs`
  `a_burst_past_a_full_command_queue_is_delayed_never_dropped`: 3,000 sends through a queue of 2, all arrive].
  `QueueFull` now means the thread is gone. The queue is sized for `T_queue` of traffic.
- **The other threads** (render, XR, agent handlers) are WS-app's to arrange with WS-state, WS-render and WS-xr
  (the plan). pe-net needs only its own thread.

## 8. What the harness drives

- **Exactly the production path:** the harness drives Core directly, with virtual time, so every scenario runs
  pe-net's real lanes, budget and congestion control. That is the plan's rule against oracles.
- **Determinism:**
  - quinn-proto's endpoint takes a fixed RNG seed (`EndpointConfig::rng_seed`) [S];
  - our provider's randomness (key shares, nonces) comes from the same seed through a test-only source;
  - time is the harness's;
  - so a scenario is a pure function of its seed. Shown in `pe-net-crypto/tests/quic.rs`: a seeded handshake
    repeats byte for byte [V].
- **What the harness must install for that** (requirements on pe-harness, @design-reviewer's ruling on
  pe-net-crypto) [S quinn-proto 0.11.19, V]:
  - quinn-proto's default connection-id generators and the client's `initial_dst_cid_provider` draw on
    `rand::rng()`, the thread's generator, outside any seed. Install `pe_net_crypto::quinn::Cids` for both:
    `EndpointConfig::cid_generator` and `ClientConfig::initial_dst_cid_provider(Cids::initial_dcid(rng))`;
  - address-validation tokens carry a wall-clock time. Set a fixed `ServerConfig::time_source`;
  - the seeded source is the `insecure-deterministic-rng` feature of pe-net-crypto. The gate checks that no
    shipped binary enables it (@provenance-eng's "shipped builds" check).
  - **Shipped binaries are built per crate** (`cargo build -p pe-app --release`), never in a workspace-wide
    build. Cargo unifies features across every member a build selects, so with pe-harness in the same build the
    seeded source would reach pe-app's binary [S cargo's feature unification; @provenance-eng].
- **The network model (WS-harness)** per link: one-way delay, seeded jitter, random and burst loss, a bottleneck
  with drop-tail or AQM queueing, reordering, and an "inbound blocked" switch for the firewall of 2.4.
- **The demo's CI run** also uses real QUIC between two processes on one machine (the plan's M1 acceptance).

## 9. Tests for M1

Gated, unless marked:

1. **Lanes:**
   - a Pose is superseded, never queued;
   - Protocol and Action arrive once each at 0-30 % random loss, and at 10 % loss most need no retransmission
     round trip (each counted; that cell runs with budget to spare, so rides are on);
   - nothing is delivered twice;
   - the ride gate (4.2), over quinn on shaped links (harness cells, the real budget path). Each cell sends one
     30-byte action every second frame at 60 Hz and nothing else, with 1 % loss: about 30 packets/s of about
     100 IP bytes, and about 134 with a ride [I, arithmetic; @design-reviewer]. Link rates count IP bytes, as a
     shaper does. Each cell stays at least 10 % away from a full link with rides on, so it comes out the same
     way every run. Each reports its measured load, so a reader can tell "rides overfilled it" from "the cell
     overfilled it":
     - **thin, the gate must close:** 28 kbit/s (3,500 B/s), about 86 % without rides and 115 % with them.
       Gated on pe-net datagram bytes over message bytes under 1.5 (3.3);
     - **room, the gate must stay open:** 64 kbit/s (8,000 B/s), about 38 % without rides and 50 % with them.
       Gated on rides being on for at least 90 % of the run. The ratio is only reported (about 2, by design).
       This catches a guard that starves rides on a link with room;
     - **the queue, in both:** `srtt - base_rtt` at p50 and p99, failing above `D_guard + 10 ms + s` at p99,
       where `s` is one serialization time of the cell's largest packet at the link's rate (about 30 ms for
       100 B at 3,500 B/s; measured from the packets sent, not assumed). So no cell passes on the ratio with a
       deep queue;
   - under a budget too small for everything, Protocol is never delayed by the lower lanes.
2. **The budget:**
   - a thin link to one peer doesn't slow traffic to the others;
   - Bulk yields under the delay guard, and Repair does not: a Repair message sent just after the link's delay
     rises arrives within about one one-way delay [V `pe-net/tests/core.rs`];
   - during a Bulk transfer, action latency stays within `min_rtt + D_guard + 10 ms` at p99 (a harness cell). A
     Repair transfer has no such bound since 1.13 (4.3); its cell measures the action latency it adds, as a
     figure, not a pass mark.
3. **The clock:**
   - convergence before frame 0 within `T_ready`, to within `E_ready`;
   - the steering rate never exceeds `S_max`;
   - session time is monotonic;
   - with four members, one telling each peer something different stays bounded;
   - a clock 0.15 % off raises `ClockFault`.
4. **The lifecycle:**
   - a wrong key fails;
   - each guard refuses with its reason, and the joiner shows it;
   - a close before the welcome counts as a refusal;
   - so does a `NotAdmitted` close after it: a join by address is welcomed at once, so its inviter's refusal ("the
     players changed": a member its welcome named left) closes a link already up. pe-net reports it as `Refused` before
     the `LinkDown`, and the joiner names it (`a_refusal_after_the_welcome_reaches_the_joiner_named`);
   - the joiner sends nothing above the transport before the welcome;
   - with the inviter's inbound blocked (a headless run), the two-way invite connects (the fallback, 2.4);
   - by hand, on Windows: after the user really declines the prompt (block rules left behind), the two-way
     invite still connects, and pe-app shows how to undo the block;
   - by hand, once per checkpoint on the two physical machines: after the user accepts Windows' allow prompt,
     the joiner's dial connects directly (the default, 2.4);
   - a third member joins through a rendezvous;
   - when both sides dial at once, both keep the same connection (6.2);
   - the joiner refuses an inviter whose hello differs (6.3);
   - a joiner is not clock-ready on the inviter's word alone at four members (5.4);
   - a welcome whose member list doesn't match the invite's pin is caught, and ends the join (6.4);
   - an address change survives, and a forged source address doesn't redirect a link;
   - after an outage, both sides hear each other within 1 s of the link's return, and the Actions missed in it
     arrive within 1 s too; a silent link sends no Repair into the outage (6.5, 3.3) [V `pe-net/tests/core.rs`].
     On the two machines, @engine-architect's K8 blackouts (0.5 s, 10 s with hands still and moving) and a 2-3 s
     drop: dark time within about 1 s of the outage, both ways.
5. **The security code:** 2.5's list.
6. **No panic** on any bytes from a peer: structured fuzzing, `crates/pe-net/tests/fuzz.rs` (the coordinator's
   ruling, with @fable-reviewer's conditions and @design-reviewer's requirements).
   - **What it is:** pure Rust, seeded and repeatable, run in the normal test suite under the normal gate. It is
     **not coverage-guided** (no libFuzzer: that is C++, which "100% Rust" keeps out), so it finds less per CPU
     hour than a guided fuzzer would.
   - **How:** valid encodings are generated, then mutated: bit flips, edge bytes, truncation, splices, edge
     varints and length-field edits.
   - **The targets:**
     - the hello, welcome and rendezvous decoders, with a strict round trip: bytes a decoder accepts must be the
       canonical encoding of what it decoded;
     - the size bounds;
     - `Link::on_datagram`, both per case and on a long-lived link, and the lane stream path, open and closed;
     - datagram sequences across link states (closed, receive-only, open, closed), replayed, reordered,
       duplicated and mutated. Under replay, each real Protocol and Action message is delivered at most once,
       a real pose only if newer than the last (Pose is latest-wins; no lane is ordered, 3.2), and no
       acknowledgement drops a message never transmitted (3.3). That last check failed at once, and was fixed;
     - **the datagram format is not canonical**, and doesn't need to be: the same items may come in another
       order, a message may appear twice, and ack ranges needn't be sorted. Nothing hashes, signs, MACs or
       deduplicates a datagram by its bytes. QUIC's packet protection covers authenticity and packet replay
       below us, and the lanes deduplicate by (lane, seq). If anything ever keys on a datagram's bytes (a MAC
       or a replay cache), it needs a canonical form and this suite's strict round trip first;
     - stream records of every kind into a live Core;
     - the hello and welcome flight before admission: nothing crosses on the lanes, and the link isn't counted
       as up;
     - raw UDP into a Core.
   - **Every failing case** is kept in `tests/fuzz_corpus/<target>.hex`, and every run replays it first.
     `PE_FUZZ_ITERS` scales the run, and `PE_FUZZ_SEED` reseeds it.
   - **Coverage** [V, rustc source coverage with branch coverage, nightly used only to measure]:
     - the decoders: 100 % of regions, lines and branches;
     - `Link::on_datagram`: 100 % of lines and branches and 97.8 % of regions. The three regions it misses
       can't be reached: an ack range's sum of two varints can't overflow a u64, the frame loop checks for
       bytes before it reads one, and `usize::try_from` can fail only on 32-bit targets.
   - **The long run:** `PE_FUZZ_ITERS=1000` [V, 2026-11-13, at pe-net 38bd1435, 348 s at idle priority]: 3 M mutated inputs for each decoder (about 0.4 M of each accepted, all canonical), 5 M datagrams (0.54 M parsed, 0.45 M messages delivered), 400 k stream records into 302 k live Core pairs (301 k faults, the expected end of a bad record), 24 k hello and welcome flights, 1.5 M raw UDP datagrams, and 200 k datagram sequences. No panic. The first long run found the non-minimal varint (3.6), which is fixed and kept in the corpus.
   - **The sequence target alone** at `PE_FUZZ_ITERS=1000` [V, 2026-11-13, at pe-net 2bd48cb8, 38 s]: 200 k
     sequences with the replay checks, no failure.
   - **cargo-fuzz** (option 2) comes back only if coverage shows paths that better generators can't reach.
7. **Measured and reported, not gated:**
   - handshake time;
   - action latency over 20 seeds by 5 delays, against the user's target that the other machine sees an action
     within 0.25 s on good links;
   - Cubic with the guard against BBR, on delay cells and loss-only cells;
   - on the loss-only (AQM) cells, what rides cost and save, with rides on against off (4.2): the loss rate
     and the number of actions that needed a retransmission round trip. The net of the two decides;
   - the share of time rides are on, including one jitter cell (Wi-Fi-like `srtt` swings past `D_guard`, where
     rides help most), to learn whether the band of 4.2 is too tight.

## 10. Parameters

Every one is a starting value to measure against [I], in seconds or bytes.

| Name | Value | Meaning |
|---|---|---|
| `T_ack` | 10 ms | Longest wait before an acknowledgement-only datagram |
| `L_browse_req` | 256 B | A browse request's bound (6.9) |
| `L_browse_list`, `N_browse_list` | 256 KiB, 1,024 | A browse list's bound and its most roots (6.9) |
| `L_browse_copy` | 32 MiB | A browsed copy's bound (6.9) |
| `N_browse`, `N_browse_src` | 8, 2 | Browse connections served at once, and from one source address (6.9) |
| `R_browse_list` | 2 a second | `List` requests per browse connection (6.9) |
| `L_browse_min` | 64 MiB | Copy bytes served a minute to one source address (6.9) |
| `T_browse_idle`, `T_browse_life`, `T_browse_hard` | 30 s, 5 min, 15 min | Browse idle limit, lifetime, hard end (6.9) |
| `R_browse`, `R_browse_min`, `R_browse_alone` | a quarter, 2 KiB/s, 1 MiB/s | The browse gate's cap and the least rate (4.5) |
| `R_browse_start`, `R_browse_ssthresh` | 8 KiB/s, 64 KiB/s | The browse rate's start and first threshold (4.5) [V] |
| `T_browse_step`, `T_browse_calm` | 200 ms, 2 s | The rate's step period, and the calm that doubles the step (4.5) [V] |
| `N_browse_fast`, `T_browse_fast_stale` | 3, 500 ms | The fast queue signal's run and staleness (4.5) [V] |
| The fast signal's baseline window | `W_base` (30 s), 1 s buckets | The least fast average it reads queue from (4.5) [V] |
| `T_browse_rate_idle` | 1 s | With nothing held back this long, the browse rate starts over (4.5) [V] |
| `L_browse_chunk`, `T_browse_burst` | 4 KiB, 40 ms | The browse gate's bucket: 40 ms of the rate, at least 1,200 B, at most 4 KiB (4.5) [V] |
| `N_ack_ranges` | 32 | Acknowledgement ranges per lane in one datagram |
| `N_voice` | 4 | Voice packets queued per link (3.7) |
| `T_voice_age` | 60 ms | A voice packet waiting longer is dropped (3.7) |
| `D_voice_guard` | 60 ms | Queueing delay above `base_rtt` at which voice pauses (it resumes below half) (3.7) |
| `L_voice` | 1,300 B | The largest voice packet (3.7) |
| `L_voice_min` | 4 B | The smallest voice item; a shorter one is a framing fault (3.7) |
| `T_voice_in`, `T_voice_burst` | 10 ms, 250 ms | Voice received per link: one packet per `T_voice_in` on average, bursts of `T_voice_burst` (3.7) |
| `r` | 2 | Datagrams a small message rides in, the first send included |
| `L_redundant` | 128 B | Largest message that gets redundancy |
| `K_redundant` | 4 | Budget over reliable send rate (both in wire bytes) below which rides stop |
| `T_rto_min` | 20 ms | Floor of the retransmission timeout's variance term |
| `N_dgram_buf` | 4 | quinn's datagram send buffer, in datagrams |
| `W_send` | 64 KiB | quinn's `send_window`, the least it is on a link between players: stream bytes it may hold, unacknowledged ones among them |
| `W_send_most` | 8 MiB | The most it is there (4.2) |
| `L_chunk` | 16 KiB | Largest Repair or Bulk write handed to quinn at once |
| `W_base` | 30 s | Window of `base_rtt` for the delay guard |
| `L_msg` | 2 MiB | Largest Protocol or Action message: an entry of `MAX_PAYLOAD` (1 MiB + 4 KiB) with its envelope, or a fetch answer pe-agree caps below it (v0.1.3 transport audit, L5: at 1 MiB, the largest entry couldn't be sent, nor an answer holding it) [V `lanes::tests::the_largest_entry_fits_one_action_message`] |
| `L_bulk` | 64 MiB | Largest Bulk message |
| `N_streams_in` | 64 | Incoming streams open at once per peer |
| `D_guard` | 25 ms | Queueing delay above `base_rtt` at which Bulk and rides pause (rides resume below half); not Repair (4.3) |
| `T_saturated` | 1 s | Oldest unacknowledged Action message before `LinkSaturated` |
| `T_sample` / `T_sample_fast` | 1 s / 0.2 s | Clock sample interval, steady / converging |
| `W_clock` / `B_clock` | 30 s / 2 s | Clock sample window / bucket |
| `E_ready` | 1 ms | Convergence before frame 0 |
| `T_ready` | 5 s | Longest convergence before a `ClockFault` |
| `T_settle` | 4 s | Steering time constant |
| `S_max` | 0.2 % | Steering rate limit |
| `T_pinned` | 10 s | Steering pinned at `S_max` before a `ClockFault` |
| `T_stagger` | 0.25 s | Gap between dials to an invite's addresses |
| `T_welcome` | 10 s | Longest from confirmation to the first Up before the connection is closed (6.4) |
| `R_rdv` / `T_rdv` | 64 / 10 s | Most rendezvous records from one peer per window (6.7) |
| `N_rdv_dials` | 64 | Mesh and rendezvous dials queued or under way past which a record adds none (6.7) |
| `L_note` / `R_note` | 64 B / 64 | The longest note, and most of them from one peer per `T_rdv` (6.11) |
| `N_standing` | 96 | Most standing connections: 64 friends and 32 who added this player (6.12) |
| `T_standing_ka` / `T_standing_idle` | 20 s / 90 s | A standing connection's keep-alive, and how long nothing may come before it has ended (6.12) |
| `L_say` / `T_say` | 16 KiB / 2 s | The longest thing said over it, and how often (6.12) |
| `T_try` / `T_probe` | 10 s / 5 s | How long one try to reach someone takes, and how long a connection has to answer before the other is kept (6.12) |
| `T_reply` | 3 s | No answer before the joiner shows a reply code |
| `T_keepalive` | 0.25 s | QUIC PING after this long with nothing received; an outage's probe (6.5) |
| `T_trip` | max(0.3 s, 3 × srtt) | No acknowledgement with packets in flight before the outage probe opens the window (6.5) |
| `T_degraded` | 1 s | Nothing heard before Degraded |
| `T_idle` | 30 s | QUIC idle timeout: Down. The longest outage a link survives on one connection (6.5) |
| `T_redial` | none | How long after a member's link closed for silence pe-net dials it again: as long as it is a member (6.5) |
| `T_redial_first` / `T_redial_max` | 0.5 s / 4 s | First gap between redial attempts, doubling up to the last (6.5) |
| `T_redial_slow_after` / `T_redial_slow` | 5 min / 15 s | From then on the gap doubles up to this (6.5) |
| `T_queue` | 1 s | Outgoing queue capacity, in traffic time |
| `L_status_query` / `L_card` | 1,200 B / 1,100 B | A status query's least size / a status card's most (6.8) |
| `R_status_src` / `R_status` / `T_status` | 16 / 64 / 1 s | Status replies to one source prefix / in all, per window (6.8) |
| `T_status_wait` | 2 s (pe-app's) | How long an asker takes replies to a query (6.8) |
| `L_also` | 4 tags | A status reply's most also-here tags (6.8) |
| `L_ids` | 1,024 | The most connection ids one session holds claimed on a machine's socket (6.1) |
| `T_retry_hold` | 10 s | How long a Retry's source id stays routable, at most a quarter of `L_ids` at once (6.1) |
| `L_here` | 8 cards | A `pe-here/1` answer's most cards (6.10) |
| `R_here_conns` / `R_here_src` / `R_here_min` | 4 / 1 / 10 a minute | `pe-here/1` connections at once / from one source address / asks a minute from one source address (6.10) |
| `T_here_idle` | 5 s | An ask's connection idles out after this (6.10) |

## 11. Open questions

- **N1. The firewall default** (2.4): settled by the user. Windows' allow prompt is the default,
  and the two-way invite is the fallback.
- **N2. What a clock fault does** (5.6): refuse the join, keep the member but mark its frames, or only report.
  The rule that a clock off by 0.1 % is a fault comes from the review. Its consequence is pe-agree's and the
  coordinator's.
- **N3. A saturated link** (4.4): pe-net reports it. What pe-agree does with a member that can't keep up falls
  under the user's R18 rulings, as file 01's proposals carry them into M3.
- **N4. Per-entry signatures against link authentication:** review file 01 proposes that the encrypted link
  authenticates the sender and only every Kth entry is signed. S1 signs every entry in M1. The proposal is the
  user's call, and not for M1.
- **N5. Redundant rides on AQM links** (4.2): the gate can't tell congestion loss from random loss. M1 measures
  it (9.7); a loss-aware rule comes before sessions with strangers if rides raise loss more than they save.

## 12. What pe-net needs from the others

- **WS-agree (pe-agree):**
  - accept messages in any order, delivered once (3.2);
  - give entry signatures their own prefix, and use `verify_strict` (2.2);
  - wait for clock-ready before a join (5.4);
  - define what the welcome carries for its join (6.4).
- **WS-seams:** S4 as in 3.1; `HostTime` as in S5.
- **WS-harness:** the network model of 8, its inbound-blocked switch, virtual time, and the seeded randomness.
- **WS-app:**
  - the network thread and the queues (7);
  - the invite and reply-code screens, and showing refusal reasons (6);
  - the admission call from governance (6.3).
- **WS-diverge:** repair messages within `L_msg`, matched by content (3.5).
- **WS-world:** blobs on Bulk within `L_bulk`, fetched by hash; small simulation blobs inside edit entries, on
  Action's stream path (3.3).
