//! Joining from a cut (app.md 4, "Joining from a cut"): A opens the world alone ([`crate::net::Endpoint::open_alone`])
//! and plays. B joins later at a reconfiguring cut E, the cut that makes A's `Admit` of B effective. At n = 2 nothing
//! becomes final in the new epoch until B votes, so A writes the `Admit` only once B has shown it can start.
//!
//! - **pe-app's messages** ([`AppMsg`]) ride the Protocol lane under [`TAG`]:
//!   - `JoinScript` and `JoinScripts`, A to B, once B is welcomed: every script version the world holds (active, or a
//!     pending commit not voided), each with its source archive and its agreed module, then their count;
//!   - `JoinBuilding`, B to A, while B builds them, and `JoinCantBuild`, B to A, if one doesn't build here;
//!   - `JoinReady`, B to A, once B's checks on the welcome passed, its clock is ready and it built every script;
//!   - `JoinBusy`, A to B, when another joiner holds the join slot: B asks again with `JoinReady` after a backoff;
//!   - `JoinWaiting`, A to B, while B's `Admit` waits for a member A hasn't heard enough from (v0.1.3's join guard);
//!   - `JoinStart`, A to B: pe-agree's start record, once E is final at A;
//!   - `JoinImported`, B to A, once B holds E's state.
//!
//!   pe-agree's wire messages start with a one-byte tag from 1 up, far below the tag's first byte, so neither can be
//!   read as the other. The simulation thread offers each Protocol message to the hook first
//!   ([`crate::sim::NetHook::claim`]), so agreement never sees pe-app's.
//! - **The inviter** ([`Inviter`]) runs one join at a time past `JoinReady` (the join slot), on the simulation thread
//!   through [`crate::net::MemberHook`]; joiners still building hold no slot and wait beside it (the builders, at most
//!   [`MAX_ADDRESS_BUILDERS`] by address, one per source address, and the invite's). Its steps ([`Step`]):
//!   1. the reply a person pastes;
//!   2. B's hello and the welcome, then the world's scripts;
//!   3. `JoinReady`, once B built them (no limit while B says it is building), which takes the slot if it is free
//!      and is answered `JoinBusy` otherwise;
//!   4. the `Admit`, written by the simulation thread;
//!   5. E final here, then `JoinStart`;
//!   6. B's import, then the new epoch's first final cut.
//!
//!   Each step starts `T_join` ([`T_JOIN`]) again, and so does each `JoinBuilding` before the joiner takes the slot:
//!   a slow build takes however long it takes (the user's ruling), and A plays on meanwhile. The join fails when a step takes longer, or at once when
//!   B's link closes or B can't build a script ([`couldnt_build`]): every member must build every script (logic.md
//!   6.2b), so a joiner that can't is refused before its `Admit` (@coordinator-opus's ruling). Before the `Admit` a failure costs nothing: A closes B's link, and another reply may come. After
//!   it the session can't confirm changes until that cut is final.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use pe_net::lifecycle::{CloseCode, Refusal};
use pe_net_crypto::identity::{Invite, Pin, Reply};
use pe_seams::agree::CutRef;
use pe_seams::{Admit, Agreement, Frame, Hash, HostTime, LineId, MemberKey, SubmitError};

use crate::genesis::Role;
use crate::leave::{capitalized, player};
use crate::world::DEV_MEMBER;

/// How long a join may take one step (app.md 4): its steps are the `Admit`, `JoinStart` sent, `JoinImported` and the
/// new epoch's first final cut, so the fetch and the catch-up each get a whole `T_join`.
pub const T_JOIN: Duration = Duration::from_secs(30);

/// How long an `Admit` waits for awaited members before anyone is told ([`Inviter::awaits_members`]): longer than a
/// live member needs to be counted at the stamp (the stamp's lead, up to 3 s, plus a round trip), and well under
/// `T_join` / 3, so a joiner is told before its own wait runs out. A `T_join` under 15 s takes `T_join` / 3 instead.
pub const WAIT_TOLD_AFTER: Duration = Duration::from_secs(5);

/// How long the inviter holds a join request it hasn't decided, from a key that may be the next reply's. pe-net closes
/// such a connection at `T_welcome` (10 s, code 8), which the joiner waits through, and the inviter's own dial carries
/// the join then. A held request older than that only welcomes a closed connection, which does nothing.
const HELD: Duration = Duration::from_secs(30);

/// Why a hello is refused once the invite has expired (@engine-architect's L1 on e7dff1eb).
pub const INVITE_EXPIRED: &str = "the invite has expired: ask for a new one";

/// Why a join is refused when the joiner couldn't build one of the world's scripts, as the inviter's console says it
/// (app.md 4): `label` names the script as builds.rs's lines do.
pub fn couldnt_build(label: &str) -> String {
    format!("their machine couldn't build script {label}")
}

/// Why a join is refused once the session's members changed since the invite was made: its pin no longer holds, so no
/// joiner's check of the welcome could pass (app.md 4's M1 limits). In practice a joiner by address (an invite's own
/// friend gets [`GOT_IN_FIRST`]) that another player's `Admit` or a departure overtook: the card as it is now can
/// pass, so it joins again (session.rs dials again). The parenthesis says so; the words before it are what older
/// builds' joiners read as a reason to dial again.
pub const PLAYERS_CHANGED: &str =
    "the players changed since the invite was made (another player got in first, or one left)";

/// Why a friend building by invite is refused when another player's `Admit` (or a departure) moved the members its
/// welcome named: not a use of theirs, so the invite stays live and unbound, and they use it again (@coordinator-opus's
/// ruling (U), 2026-11-29). Any failure of the friend's own spends it.
pub const GOT_IN_FIRST: &str = "another player got in first: use the same invite again";

/// How many `T_join`s in all an `Admit` may wait for its key's departure to reach the world
/// ([`Inviter::awaits_departure`]) before the join fails.
const DEPARTURE_WAIT: u64 = 4;

/// Where an opener's session publishes its current invite ([`Inviter::with_invite_slot`]): one per process, kept
/// across sessions like the replies' slot.
pub type InviteNow = Arc<std::sync::Mutex<Option<Published>>>;

/// The opener's current invite, and why no friend can use it now, if none can: the menu's "Invite a friend" says that
/// instead of copying it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub invite: Invite,
    /// [`crate::address::FULL`] once the session holds MAX_PLAYERS, or [`INVITE_IN_USE`] while a friend's join holds it.
    pub unavailable: Option<&'static str>,
    /// A join the invite isn't bound to (a join by address) holds the join slot: a friend with the invite builds
    /// beside it, and its `JoinReady` waits for the slot ([`AppMsg::JoinBusy`]).
    pub busy: bool,
}

/// Why the opener's current invite can't be passed on while a player's join holds it: it binds to that player, and a
/// fresh one replaces it once they are in, or once their join fails.
pub const INVITE_IN_USE: &str = "a player is joining with your invite: a new one comes once they're in";

/// How many epochs' members the inviter keeps for a `JoinStart` ([`Inviter`]): E ends the epoch the joiner's `Admit`
/// was final in, one or two back at most.
const EPOCHS_KEPT: usize = 8;

/// Why a hello with this session's invite is refused once another player has taken it (joins at n >= 3, the
/// coordinator's ruling 11-28 after @fable-reviewer): an invite binds to the first key that uses it.
pub const INVITE_TAKEN: &str = "another player is using this invite: ask for a new one";

/// Why a hello with this session's invite is refused once the player it bound to is a member.
pub const INVITE_USED: &str = "this invite has been used: ask for a new one";

/// Why a member's own join request is refused: one whose link dropped and that came back by its invite, a restarted
/// process. At n = 2 it is still a member, no cut can be final without its vote, and restarting in place (`Rechain`)
/// isn't built (agreement.md 8), so nothing lets it back in (@coordinator-opus).
pub const BACK_AFTER_DROP: &str = "this session can't take you back after a drop: one of you presses New session, \
     and the other joins them by address";

/// Why a joiner by address is refused when [`MAX_ADDRESS_BUILDERS`] joiners by address are building already, or one
/// from its address is: nobody is evicted for it (@coordinator-opus's ruling).
pub const BUSY: &str = "busy: other players are joining; try again later";

/// Why a `JoinReady` from a key that isn't building here is refused: never a fresh claim on the slot.
pub const NOT_JOINING: &str = "this session holds no join of yours";

/// Why a join is refused by a member without an admin grant (M2 F5 piece A; design note 6.1, engine-architect's M3).
/// Only an admin's `Admit` has an effect, so this member's own would do nothing and the joiner would wait for ever;
/// and from M2 F4b a member that stamps an admin action without a grant is removed from the session (@coordinator-opus,
/// 2026-12-08). So it lets nobody in.
pub const NOT_ADMIN: &str = "only an admin can let you in, and this player isn't one: join through an admin";

/// How many joiners by address may build at once; an invite's joiner sits outside the cap.
pub const MAX_ADDRESS_BUILDERS: usize = 4;

/// The source a joiner by address is counted under, one builder each: an IPv4 address, or an IPv6 address's /64,
/// since one host usually holds a whole /64 (@shader-reviewer's L1). A v4-mapped v6 address counts as its v4.
pub fn source_of(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip {
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => std::net::IpAddr::V4(v4),
            None => std::net::IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        },
        v4 => v4,
    }
}

/// The tag pe-app's own Protocol-lane messages start with (module doc).
pub const TAG: &[u8] = b"pe.app/";

const K_READY: u8 = 1;
const K_START: u8 = 2;
const K_IMPORTED: u8 = 3;
const K_SCRIPT: u8 = 4;
const K_SCRIPTS: u8 = 5;
const K_BUILDING: u8 = 6;
const K_CANT_BUILD: u8 = 7;
const K_BUSY: u8 = 8;
const K_WAITING: u8 = 9;

/// One script version a joiner builds before it is admitted (app.md 4): its version V (the archive's hash), the
/// module the session agreed on for it, how the consoles name it, and its source archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinScript {
    pub v: Hash,
    pub module: Hash,
    pub label: String,
    pub archive: Arc<[u8]>,
}

/// pe-app's messages on the Protocol lane (module doc).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppMsg {
    /// B to A: the welcome passed B's checks and B's clock is ready (transport.md 5.4).
    JoinReady,
    /// A to B: pe-agree's start record of the epoch that admitted B (S3's `epoch_start`), once E is final at A, and
    /// the members of the epoch that ended at E, as A names them: B checks E's certificate against those (app.md 4,
    /// "An invite after the players changed"), not against its welcome's, since a leave may land between the two.
    JoinStart { start: Vec<u8>, ended: Vec<MemberKey> },
    /// B to A: B holds E's state (pe-diverge's join is `Joined`).
    JoinImported,
    /// A to B: one of the world's scripts, to build before `JoinReady`.
    JoinScript(JoinScript),
    /// A to B: the `JoinScript`s of this batch are sent, this many.
    JoinScripts(u32),
    /// B to A: B is building the scripts, `done` of `total` built.
    JoinBuilding { done: u32, total: u32 },
    /// B to A: B couldn't build script `label`, for `reason` (the failure's kind; its detail, which can name local
    /// paths, stays on B).
    JoinCantBuild { label: String, reason: String },
    /// A to B: another joiner holds the join slot; B asks again with `JoinReady` after a backoff ([`BUSY_BACKOFF`]).
    JoinBusy,
    /// A to B: B's `Admit` waits for these members, which A can't yet count as having sent everything they stamped
    /// before B was ready (v0.1.3's join guard, [`Inviter::awaits_members`]). B waits `T_join` again from each one.
    JoinWaiting(Vec<MemberKey>),
}

/// How long a joiner waits after each `JoinBusy` before its next `JoinReady`: 1, 2, 4, then 8 s each time after.
pub const BUSY_BACKOFF: [Duration; 4] =
    [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4), Duration::from_secs(8)];

impl AppMsg {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = TAG.to_vec();
        match self {
            AppMsg::JoinReady => b.push(K_READY),
            AppMsg::JoinStart { start, ended } => {
                b.push(K_START);
                b.extend_from_slice(&u16::try_from(ended.len()).unwrap_or(u16::MAX).to_le_bytes());
                for m in ended.iter().take(usize::from(u16::MAX)) {
                    b.extend_from_slice(&m.0);
                }
                b.extend_from_slice(start);
            }
            AppMsg::JoinImported => b.push(K_IMPORTED),
            AppMsg::JoinScript(s) => {
                b.push(K_SCRIPT);
                b.extend_from_slice(&s.v.0);
                b.extend_from_slice(&s.module.0);
                push_str(&mut b, &s.label);
                b.extend_from_slice(&s.archive);
            }
            AppMsg::JoinScripts(n) => {
                b.push(K_SCRIPTS);
                b.extend_from_slice(&n.to_le_bytes());
            }
            AppMsg::JoinBuilding { done, total } => {
                b.push(K_BUILDING);
                b.extend_from_slice(&done.to_le_bytes());
                b.extend_from_slice(&total.to_le_bytes());
            }
            AppMsg::JoinCantBuild { label, reason } => {
                b.push(K_CANT_BUILD);
                push_str(&mut b, label);
                b.extend_from_slice(reason.as_bytes());
            }
            AppMsg::JoinBusy => b.push(K_BUSY),
            AppMsg::JoinWaiting(ms) => {
                b.push(K_WAITING);
                b.push(u8::try_from(ms.len()).unwrap_or(u8::MAX));
                for m in ms.iter().take(usize::from(u8::MAX)) {
                    b.extend_from_slice(&m.0);
                }
            }
        }
        b
    }

    /// `None` if `bytes` aren't pe-app's (no [`TAG`]); `Some(None)` if they carry the tag but are no message this
    /// build knows.
    pub fn decode(bytes: &[u8]) -> Option<Option<AppMsg>> {
        let rest = bytes.strip_prefix(TAG)?;
        Some(match rest.split_first() {
            Some((&K_READY, [])) => Some(AppMsg::JoinReady),
            Some((&K_START, rest)) => decode_start_msg(rest),
            Some((&K_IMPORTED, [])) => Some(AppMsg::JoinImported),
            Some((&K_BUSY, [])) => Some(AppMsg::JoinBusy),
            Some((&K_WAITING, rest)) => decode_waiting(rest),
            Some((&K_SCRIPT, rest)) => decode_script(rest),
            Some((&K_SCRIPTS, n)) => <[u8; 4]>::try_from(n).ok().map(|n| AppMsg::JoinScripts(u32::from_le_bytes(n))),
            Some((&K_BUILDING, n)) if n.len() == 8 => Some(AppMsg::JoinBuilding {
                done: u32::from_le_bytes(n[..4].try_into().ok()?),
                total: u32::from_le_bytes(n[4..].try_into().ok()?),
            }),
            Some((&K_CANT_BUILD, rest)) => {
                let (label, rest) = take_str(rest)?;
                Some(AppMsg::JoinCantBuild { label, reason: String::from_utf8(rest.to_vec()).ok()? })
            }
            _ => None,
        })
    }
}

/// `JoinStart`'s body: the ended epoch's member count (u16, little-endian), its keys, then the start record.
fn decode_start_msg(rest: &[u8]) -> Option<AppMsg> {
    let (n, rest) = rest.split_first_chunk::<2>()?;
    let n = usize::from(u16::from_le_bytes(*n));
    let keys = rest.get(..n.checked_mul(32)?)?;
    let ended = keys.as_chunks::<32>().0.iter().map(|k| MemberKey(*k)).collect();
    Some(AppMsg::JoinStart { start: rest[n * 32..].to_vec(), ended })
}

/// `JoinWaiting`'s body: the count (one byte), then exactly that many keys.
fn decode_waiting(rest: &[u8]) -> Option<AppMsg> {
    let (&n, keys) = rest.split_first()?;
    if keys.len() != usize::from(n) * 32 {
        return None;
    }
    Some(AppMsg::JoinWaiting(keys.as_chunks::<32>().0.iter().map(|k| MemberKey(*k)).collect()))
}

/// A label of at most 255 bytes, its length first (cut at a character boundary).
fn push_str(b: &mut Vec<u8>, s: &str) {
    let mut end = s.len().min(255);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    b.push(end as u8);
    b.extend_from_slice(&s.as_bytes()[..end]);
}

fn take_str(b: &[u8]) -> Option<(String, &[u8])> {
    let (&n, rest) = b.split_first()?;
    let (s, rest) = rest.split_at_checked(usize::from(n))?;
    Some((String::from_utf8(s.to_vec()).ok()?, rest))
}

fn decode_script(b: &[u8]) -> Option<AppMsg> {
    let (v, b) = b.split_at_checked(32)?;
    let (module, b) = b.split_at_checked(32)?;
    let (label, archive) = take_str(b)?;
    Some(AppMsg::JoinScript(JoinScript {
        v: Hash(v.try_into().ok()?),
        module: Hash(module.try_into().ok()?),
        label,
        archive: archive.into(),
    }))
}

/// The largest `JoinStart` payload (the start record and `ended` members' keys): pe-net's largest Protocol message,
/// less the tag, the kind and the count.
pub fn max_start_len() -> usize {
    pe_net::lanes::LaneParams::default().l_msg - TAG.len() - 1 - 2
}

/// What the inviter reads of agreement once a tick ([`Inviter::tick`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct AgreeAt {
    pub(crate) members: Vec<MemberKey>,
    pub(crate) epoch: u64,
    pub(crate) final_height: u64,
    pub(crate) final_cut: Option<CutRef>,
}

/// A join's steps at the inviter, in order (module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    /// The reply was taken and pe-net dials the joiner: its hello is awaited.
    Dialing,
    /// Welcomed at the transport: the world's scripts go to it, and its `JoinReady` is awaited once it built them.
    Welcomed,
    /// Ready: the simulation thread is to write the `Admit` ([`Inviter::take_entry`]).
    Ready,
    /// The `Admit` is in this member's chain: E, the cut that makes it effective, is awaited here.
    Admitted,
    /// E is final here and `JoinStart` went out: the joiner's import is awaited.
    Started,
    /// The joiner holds E's state: its first vote, the new epoch's first final cut, is awaited.
    Imported,
}

/// What the inviter asks of the network; [`crate::net::MemberHook`] turns each into a pe-net command.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Dial the joiner this reply names.
    TakeReply(Reply),
    /// Welcome this key at the transport, naming the current epoch's members.
    Welcome(MemberKey),
    /// Close this key's connection, saying why.
    Refuse(MemberKey, Refusal),
    /// One of pe-app's messages to this key, on the Protocol lane.
    Send(MemberKey, AppMsg),
    /// The clock's members: every member but this machine (transport.md 5.3).
    ClockMembers(Vec<MemberKey>),
    /// Keep E's state servable for this joiner until it has fetched it (pe-diverge's `expect_join`): at n >= 3 the
    /// others make later cuts final meanwhile, past which E would no longer be served.
    ExpectJoin(MemberKey, CutRef),
}

/// The inviter's counts, for tests and diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinStats {
    /// Joins started by a hello carrying this invite's id (invite-only, the user's ruling).
    pub by_invite: u64,
    /// Joins by address started (a live ticket from a visible address), and those refused (M2).
    pub by_address: u64,
    pub by_address_refused: u64,
    /// Replies taken, and replies refused (another invite's, expired, a member's, or a join already in flight).
    pub replies: u64,
    pub replies_refused: u64,
    /// Joins welcomed at the transport, admitted (the `Admit` written), started (`JoinStart` sent), joined (the new
    /// epoch's first cut final) and failed.
    pub welcomed: u64,
    pub admitted: u64,
    pub started: u64,
    pub joined: u64,
    pub failed: u64,
}

/// A join: the one in the slot (past its `JoinReady`), or a joiner still building.
#[derive(Clone, Debug)]
struct Join {
    key: MemberKey,
    /// Its key has been among the members (its `Admit` final): a key that then leaves them can't finish the join.
    was_member: bool,
    step: Step,
    /// When it last took a step: `T_join` runs from here.
    since: HostTime,
    /// The final height when E became final here: the new epoch's first final cut is above it.
    e_height: Option<u64>,
    /// It failed after its `Admit` was written: the new epoch's first final cut may still come, and ends it.
    failed: bool,
    /// The script versions sent to the joiner to build ([`Inviter::offer_scripts`]); `None` until the first batch.
    sent: Option<BTreeSet<Hash>>,
    /// How many scripts the last batch sent held: a `JoinBuilding` counts only for a batch of at least one, and only
    /// with its count, so a joiner with nothing to build can't hold the join (@shader-reviewer's M1).
    batch: u32,
    /// The joiner counts among this machine's clock members (from its first `JoinReady`).
    clocked: bool,
    /// The console said the joiner is building the scripts.
    building_told: bool,
    /// The permission bits its `Admit` gives: every joiner is an admin ([`Role::Joiner`]), by address too (the user's
    /// admins ruling, ruled for join by address on 11-29: B4's Guest is gone with the invites).
    perms: u32,
    /// The epoch and members its welcome named: the session's when it started (for a join by address the card the
    /// joiner read named the same, or its own check of the welcome fails). A hello again before `JoinReady` from a
    /// session whose members moved since fails the join.
    pin: Option<Pin>,
    /// The final height when the joiner's `JoinImported` came: the first final cut above it ends the join. At n >= 3
    /// the others make cuts final without the joiner, so a cut above E alone doesn't mean it voted.
    imported_height: Option<u64>,
    /// The source its hello came from, for a join by address (one builder per source, [`source_of`]); `None` by
    /// invite.
    source: Option<std::net::IpAddr>,
    by_address: bool,
    /// When its `Admit` first waited for its key's departure to reach the world ([`Inviter::awaits_departure`]).
    awaiting_since: Option<HostTime>,
    /// Its link came up here (pe-net's `LinkUp`). Only such a link's close fails the join ([`Inviter::on_link_down`]):
    /// a dial pe-net closed before it came up isn't the joiner's link.
    up: bool,
    /// The frame at which its `Admit` was first ready to go: the members it waits for are counted there
    /// ([`Inviter::awaits_members`]).
    ready_frame: Option<Frame>,
    /// When its `Admit` started waiting for the members awaited at `ready_frame`.
    wait_since: Option<HostTime>,
    /// The members its `Admit` waits for, as last seen past [`WAIT_TOLD_AFTER`], and when the joiner was last told.
    waiting_told: Vec<MemberKey>,
    waiting_sent: Option<HostTime>,
}

impl Join {
    fn new(key: MemberKey, perms: u32, pin: Option<Pin>, now: HostTime) -> Join {
        Join {
            key,
            step: Step::Dialing,
            since: now,
            e_height: None,
            failed: false,
            sent: None,
            batch: 0,
            clocked: false,
            building_told: false,
            perms,
            pin,
            was_member: false,
            imported_height: None,
            source: None,
            by_address: false,
            awaiting_since: None,
            up: false,
            ready_frame: None,
            wait_since: None,
            waiting_told: Vec::new(),
            waiting_sent: None,
        }
    }
}

/// The inviter's side of joins (module doc): its invite, the replies a person pastes, and the one join in flight.
pub struct Inviter {
    me: MemberKey,
    /// The session's line: the invite's pin hashes the members under it.
    line: LineId,
    invite: Invite,
    replies: Receiver<Reply>,
    /// How long a join step may take before the join fails, ns. Shared ([`Inviter::t_join_handle`]), so a test can run
    /// its setup under the product's `T_join` and shorten it once its cut is final.
    t_join: Arc<AtomicU64>,
    /// The join slot: the join past its `JoinReady`, one at a time.
    join: Option<Join>,
    /// The joiners still building, by key: welcomed, sent the world's scripts, holding no slot.
    builders: BTreeMap<MemberKey, Join>,
    /// Join requests not decided yet, from keys that may be the next reply's, with when each came.
    held: BTreeMap<MemberKey, HostTime>,
    /// The key the invite is bound to: the first that used it (the coordinator's ruling 11-28). Until its `Admit` is
    /// final only that key may use it again; then it is [`Inviter::invite_used`].
    invite_bound: Option<MemberKey>,
    /// The ids of this session's invites already used (their player is a member), refused with [`INVITE_USED`]. In
    /// memory with the invite, per session: an id is honoured only while this inviter, which holds the set covering
    /// it, runs (app.md 4). A restart in place that restored invites would persist the set with them.
    spent: std::collections::BTreeSet<[u8; 8]>,
    /// How long each invite lasts: the first one's life, given to each fresh one.
    invite_life: u64,
    /// Where the session's current invite is published: the menu's "Invite a friend" and the console read it.
    invite_now: Option<InviteNow>,
    /// The members of each epoch this machine has been in, the last [`EPOCHS_KEPT`]: a joiner's `JoinStart` names
    /// those of the epoch that ended at its E.
    epochs: BTreeMap<u64, Vec<MemberKey>>,
    /// The `Admit` for the simulation thread to write, taken once.
    entry: Option<Vec<u8>>,
    /// The key whose `Admit` waits for its departure to reach the world, once told ([`Inviter::awaits_departure`]).
    awaiting_told: Option<MemberKey>,
    acts: Vec<Act>,
    notices: Vec<String>,
    pub stats: JoinStats,
    /// Join by address (M2, `crate::address`): the card and its tickets, while the session's world is visible.
    pub(crate) address: Option<crate::address::Opener>,
    /// (M2 F5 piece A) Whether this member holds an admin grant: from the certified state it started from
    /// ([`Inviter::with_start_grant`]), then from the agreed world each tick ([`Inviter::set_admins`]); `None` while
    /// neither has said. A known `false` refuses joins;
    /// an `Admit` is handed out only on a known `true` (@coordinator-opus's ruling, 2026-12-08: an honest client never
    /// stamps an admin action on a guess, since F4b removes a member that stamps one without a grant).
    admin: Option<bool>,
}

impl Inviter {
    /// The join timeout, shared: a test shortens it after its setup (net.rs's held-join test). The inviter reads it at
    /// each check, so a change applies to the step in flight.
    pub fn t_join_handle(&self) -> Arc<AtomicU64> {
        self.t_join.clone()
    }

    /// The inviter of `invite`, made in the session on `line`, taking replies from `replies`.
    pub fn new(me: MemberKey, line: LineId, invite: Invite, replies: Receiver<Reply>, t_join: Duration) -> Inviter {
        let invite_life = invite.expiry_unix_s.saturating_sub(crate::net::unix_now()).max(60);
        Inviter {
            me,
            line,
            invite,
            replies,
            t_join: Arc::new(AtomicU64::new(u64::try_from(t_join.as_nanos()).unwrap_or(u64::MAX))),
            join: None,
            builders: BTreeMap::new(),
            held: BTreeMap::new(),
            invite_bound: None,
            spent: std::collections::BTreeSet::new(),
            invite_life,
            invite_now: None,
            epochs: BTreeMap::new(),
            entry: None,
            awaiting_told: None,
            acts: Vec::new(),
            notices: Vec::new(),
            stats: JoinStats::default(),
            address: None,
            admin: None,
        }
    }

    /// (M2 F5 piece A; @fable-reviewer's fix) This member's admin grant in the certified state it started from: the
    /// genesis record's roles for the member that made the session, the start record's governance table for a joiner
    /// (its import is checked against that start's root). It holds until the replica's first agreed state, which a
    /// joiner reaches only after its own first agreed cut, so a member that has just joined can let others in. Never
    /// the predicted present world: a predicted entry can still be voided.
    pub fn with_start_grant(mut self, admin: bool) -> Inviter {
        self.admin = Some(admin);
        self
    }

    /// (M2 F5 piece A) The agreed world's admins, each tick: when this member has no admin grant it lets nobody in
    /// ([`NOT_ADMIN`]). A join that hasn't reached its `Admit` fails, saying so, and its `Admit` is never handed out
    /// ([`Inviter::take_entry`]), so an honest member never stamps an admin action without a grant. A join at its
    /// `Admit` or past it goes on untouched: its `Admit` was stamped while this member held the grant.
    pub fn set_admins(&mut self, admins: Option<&[MemberKey]>, members: &[MemberKey], now: HostTime) {
        // No agreed world: the last known answer stands.
        let Some(admins) = admins else { return };
        let admin = admins.contains(&self.me);
        let was = self.admin.replace(admin);
        if was != Some(admin) {
            self.publish(members);
        }
        if admin || was == Some(false) {
            return;
        }
        let slot = self.join.as_ref().filter(|j| j.step < Step::Admitted).map(|j| j.key);
        let keys: Vec<MemberKey> = self.builders.keys().copied().chain(slot).collect();
        for key in keys {
            self.fail_key(key, NOT_ADMIN, members, now);
        }
        for key in std::mem::take(&mut self.held).into_keys() {
            self.acts.push(Act::Refuse(key, refusal(NOT_ADMIN)));
        }
    }

    /// Whether this member is known to hold no admin grant ([`Inviter::set_admins`]).
    fn not_admin(&self) -> bool {
        self.admin == Some(false)
    }

    /// Publish the current invite in `slot`, now and at each fresh one (joins at n >= 3).
    pub fn with_invite_slot(mut self, slot: InviteNow) -> Inviter {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Published { invite: self.invite.clone(), unavailable: None, busy: false });
        self.invite_now = Some(slot);
        self
    }

    /// Publish the current invite and why it can't be used now ([`Published`]), if either changed.
    fn publish(&self, members: &[MemberKey]) {
        let Some(slot) = &self.invite_now else { return };
        let unavailable = if self.not_admin() {
            Some(NOT_ADMIN)
        } else if members.len() >= crate::address::MAX_PLAYERS {
            Some(crate::address::FULL)
        } else if self.invite_bound.is_some() {
            Some(INVITE_IN_USE)
        } else {
            None
        };
        let busy = unavailable.is_none() && self.join.is_some();
        let mut s = slot.lock().unwrap_or_else(|e| e.into_inner());
        if !s.as_ref().is_some_and(|p| p.invite == self.invite && p.unavailable == unavailable && p.busy == busy) {
            *s = Some(Published { invite: self.invite.clone(), unavailable, busy });
        }
    }

    /// The session's current invite: a fresh one replaces each one used.
    pub fn invite(&self) -> &Invite {
        &self.invite
    }

    /// The invite is used (its player is a member), or the join it bound to failed before its `Admit`: its id is spent,
    /// and a fresh one, with a new id and a full life, pinned to the session as it is now, replaces it (the
    /// coordinator's rulings 11-28). `since` ends the console's line: why there is a new invite.
    fn rotate(&mut self, members: &[MemberKey], epoch: u64, _since: &str) {
        self.spent.insert(self.invite.id);
        self.invite_bound = None;
        let mut id = [0u8; 8];
        if pe_net_crypto::random::os().fill(&mut id).is_err() {
            crate::err!("join: no randomness for a fresh invite; inviting by invite stops here");
            return;
        }
        self.invite = Invite {
            id,
            expiry_unix_s: crate::net::unix_now().saturating_add(self.invite_life),
            pin: Some(Pin { epoch, members: pe_agree::core::members_hash(self.line, epoch, members).0 }),
            ..self.invite.clone()
        };
        self.publish(members);
    }

    /// Whether this session's invite may start a join for `key` now: not spent, and not bound to another key.
    fn invite_refusal(&self, key: MemberKey) -> Option<&'static str> {
        match self.invite_bound {
            Some(k) if k != key => Some(INVITE_TAKEN),
            _ => None,
        }
    }

    /// The session's pin now: what a joiner's welcome names.
    fn pin_now(&self, members: &[MemberKey], epoch: u64) -> Pin {
        Pin { epoch, members: pe_agree::core::members_hash(self.line, epoch, members).0 }
    }

    /// Answer status queries and take joins by address (M2), signing the card with this machine's identity `seed`
    /// and naming the domain `label`.
    pub fn with_address(mut self, seed: [u8; 32], label: String) -> Inviter {
        self.address = Some(crate::address::Opener::new(seed, self.me, self.line, label));
        self
    }

    /// Who may join by address now, as the hook just read it from the agreed world (judged at request time).
    pub(crate) fn note_visibility(&mut self, v: pe_world::components::Visibility) {
        if let Some(a) = self.address.as_mut() {
            a.note_visibility(v);
        }
    }

    /// The join by address side, if this session has one.
    pub fn address(&self) -> Option<&crate::address::Opener> {
        self.address.as_ref()
    }

    /// Once a second, the status card pe-net is to answer with, if it changed (`crate::address::Opener::tick`).
    pub(crate) fn address_tick(
        &mut self,
        now: HostTime,
        visibility: pe_world::components::Visibility,
        admins: Vec<MemberKey>,
        members: Vec<MemberKey>,
        epoch: u64,
    ) -> Option<Option<Vec<u8>>> {
        // The card says "joining, try again" only once no joiner by address could be taken: the builders are full.
        let joining = self.builders.values().filter(|j| j.by_address).count() >= MAX_ADDRESS_BUILDERS;
        let a = self.address.as_mut()?;
        a.tick(now, crate::net::unix_now(), crate::address::Facts { visibility, members, admins, epoch, joining })
    }

    /// Whether the address side's once-a-second tick is due.
    pub(crate) fn address_due(&self, now: HostTime) -> bool {
        self.address.as_ref().is_some_and(|a| a.due(now))
    }

    /// The join furthest along: the slot's, or else the first builder's (by key). Its key, its step, and whether it
    /// failed after its `Admit`.
    pub fn join(&self) -> Option<(MemberKey, Step, bool)> {
        self.join.as_ref().or_else(|| self.builders.values().next()).map(|j| (j.key, j.step, j.failed))
    }

    /// `key`'s join, in the slot or building: its step, and whether it failed after its `Admit`.
    pub fn join_of(&self, key: MemberKey) -> Option<(Step, bool)> {
        self.find(key).map(|j| (j.step, j.failed))
    }

    /// The keys building, in key order (the slot's excluded).
    pub fn builders(&self) -> Vec<MemberKey> {
        self.builders.keys().copied().collect()
    }

    fn find(&self, key: MemberKey) -> Option<&Join> {
        self.join.as_ref().filter(|j| j.key == key).or_else(|| self.builders.get(&key))
    }

    fn find_mut(&mut self, key: MemberKey) -> Option<&mut Join> {
        match &mut self.join {
            Some(j) if j.key == key => Some(j),
            _ => self.builders.get_mut(&key),
        }
    }

    /// The clock's members (transport.md 5.3): every member but this machine, and each joiner whose clock was ready
    /// here (its first `JoinReady`), in the slot or building again. A joiner that has been a member is one no more:
    /// off the members it has left (or was removed), and its join ends at the next tick, so it isn't put back here
    /// (M2 F6 A: kept, pe-net would never close its link, and a leaver at n = 3 waited out its quit).
    fn clock(&self, members: &[MemberKey]) -> Vec<MemberKey> {
        let mut clock: Vec<MemberKey> = members.iter().copied().filter(|m| *m != self.me).collect();
        let joiners =
            self.join.iter().chain(self.builders.values()).filter(|j| j.clocked && !j.failed && !j.was_member);
        clock.extend(joiners.map(|j| j.key).filter(|k| !members.contains(k)));
        clock.sort();
        clock.dedup();
        clock
    }

    /// The list pe-net's clock and links take ([`Inviter::clock`]): the members but this machine, and each joiner
    /// whose clock is ready here. A list that drops such a joiner reads to pe-net as its removal, closing its link
    /// mid-join (M2 F6 A), so every list this machine gives pe-net while it invites is this one.
    pub fn clock_members(&self, members: &[MemberKey]) -> Vec<MemberKey> {
        self.clock(members)
    }

    /// The network's part of what the inviter decided since the last call.
    pub fn take_acts(&mut self) -> Vec<Act> {
        std::mem::take(&mut self.acts)
    }

    /// What the console should say since the last call.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// The `Admit` the simulation thread is to write, once, when the joiner built every script the world holds now
    /// (`scripts`, [`crate::sim::WorldFacts::join_scripts`]). A version that came after the joiner's batch goes to it
    /// instead, and the join waits for its `JoinReady` again, holding the slot; so does one this member committed that the world hasn't
    /// stepped yet (`unstepped`), until it has. From the joiner's first `JoinReady` this member's own script commits
    /// wait ([`Inviter::holds_script_commits`]), so this ends.
    pub fn take_entry(&mut self, scripts: &[JoinScript], unstepped: bool, now: HostTime) -> Option<Vec<u8>> {
        // Only on a known admin grant (piece A): while it is unknown the join waits at Ready, and once it is known
        // to be missing `set_admins` has failed the join.
        if self.admin != Some(true) {
            return None;
        }
        let j = self.join.as_mut()?;
        self.entry.as_ref()?;
        if unstepped {
            j.since = now;
            return None;
        }
        let sent = j.sent.get_or_insert_with(BTreeSet::new);
        let new: Vec<JoinScript> = scripts.iter().filter(|s| !sent.contains(&s.v)).cloned().collect();
        if !new.is_empty() {
            // B keeps the slot: it is a clock member already, and this member's script commits wait, so the round ends
            // (a builder that is also a clock member would let a second joiner take the slot beside it).
            self.entry = None;
            j.step = Step::Welcomed;
            j.since = now;
            let key = j.key;
            self.send_scripts(key, new);
            return None;
        }
        self.entry.take()
    }

    /// Whether a joiner waits for the world's scripts ([`Inviter::offer_scripts`]): one is welcomed and none were
    /// sent to it yet. Only then is the world's list worth reading.
    pub fn wants_scripts(&self) -> bool {
        self.builders.values().any(|j| j.step == Step::Welcomed && j.sent.is_none() && !j.failed)
    }

    /// The world's scripts, for the joiner to build before its `JoinReady` (app.md 4): each as a `JoinScript`, then
    /// their count. Only once per join, while [`Inviter::wants_scripts`]; a later version goes from
    /// [`Inviter::take_entry`].
    pub fn offer_scripts(&mut self, scripts: Vec<JoinScript>, now: HostTime) {
        let wanting: Vec<MemberKey> = (self.builders.values())
            .filter(|j| j.step == Step::Welcomed && j.sent.is_none() && !j.failed)
            .map(|j| j.key)
            .collect();
        for key in wanting {
            if let Some(j) = self.builders.get_mut(&key) {
                j.since = now;
            }
            self.send_scripts(key, scripts.clone());
        }
    }

    fn send_scripts(&mut self, key: MemberKey, scripts: Vec<JoinScript>) {
        let n = u32::try_from(scripts.len()).unwrap_or(u32::MAX);
        let Some(j) = self.find_mut(key) else { return };
        j.batch = n;
        j.sent.get_or_insert_with(BTreeSet::new).extend(scripts.iter().map(|s| s.v));
        for s in scripts {
            self.acts.push(Act::Send(key, AppMsg::JoinScript(s)));
        }
        self.acts.push(Act::Send(key, AppMsg::JoinScripts(n)));
    }

    /// Whether the `Admit` waiting must wait longer: its key is one agreement removed for silence whose departure the
    /// world hasn't followed yet (S3 v1.14 `awaiting_departure`), so agreement would void it (coordinator). It stays queued, the join's clock doesn't fail it for the wait (about a round trip), and the
    /// console says the player is rejoining, once.
    pub fn awaits_departure(&mut self, awaiting: &[MemberKey], now: HostTime) -> bool {
        let Some(j) = &mut self.join else { return false };
        if self.entry.is_none() || !awaiting.contains(&j.key) {
            return false;
        }
        // At most DEPARTURE_WAIT x `T_join` in all: a departure that never goes final must not hold the join, and the
        // invite bound to its key, forever (@engine-architect's Low on J). Past it the `Admit` still waits, but the
        // join's clock runs, so `T_join` fails it before its `Admit` and a fresh invite replaces the bound one.
        let since = *j.awaiting_since.get_or_insert(now);
        let cap = self.t_join.load(Ordering::Relaxed).saturating_mul(DEPARTURE_WAIT);
        if u64::try_from(now.0.saturating_sub(since.0)).unwrap_or(0) <= cap {
            j.since = now;
        }
        if self.awaiting_told != Some(j.key) {
            self.awaiting_told = Some(j.key);
            self.notices.push(rejoining(j.key));
        }
        true
    }

    /// Whether the `Admit` waiting must wait for other members (v0.1.3's join guard; the user's U3 (b), 11-30): v0.1.3
    /// carries no entry of the old epoch past its end, so the `Admit` goes only once this machine can count every
    /// member as having sent all it stamped before `frame`, the frame it is first asked at (the tick's stamp, pinned).
    /// `awaited` names the members it can't yet (S3 v1.23 `Agreement::awaited`).
    ///
    /// - Live members are awaited too, for about the stamp's lead plus a round trip, so for [`WAIT_TOLD_AFTER`] the
    ///   wait is silent (@fable-reviewer's M1). Past it the console says whom it waits for, and again when a member
    ///   joins the list (not when one leaves it, @engine-architect's L1), and the joiner hears the list every
    ///   `T_join` / 3 ([`AppMsg::JoinWaiting`]), which keeps it waiting.
    /// - A silent member holds the join for as long as it stays silent: the join's clock doesn't run meanwhile (a known
    ///   limit the user accepted for v0.1.3; M2's frame signatures remove the guard).
    /// - A wait that lasted past `WAIT_TOLD_AFTER` is taken again from `frame` once it clears, since another member may
    ///   have gone silent after the pinned frame meanwhile (@fable-reviewer's L1).
    pub fn awaits_members(&mut self, frame: Frame, awaited: impl Fn(Frame) -> Vec<MemberKey>, now: HostTime) -> bool {
        let Some(j) = &mut self.join else { return false };
        if self.entry.is_none() {
            return false;
        }
        let (key, me) = (j.key, self.me);
        let list = |f: Frame| -> Vec<MemberKey> { awaited(f).into_iter().filter(|m| *m != key && *m != me).collect() };
        let at = *j.ready_frame.get_or_insert(frame);
        let mut waits = list(at);
        // A T_join under 15 s shortens the grace to T_join / 3, so the joiner is told before its own wait runs out
        // (@fable-reviewer's nit on a43667c26).
        let every = self.t_join.load(Ordering::Relaxed) / 3;
        let grace = u64::try_from(WAIT_TOLD_AFTER.as_nanos()).unwrap_or(u64::MAX).min(every);
        let waited = |since: HostTime| u64::try_from(now.0.saturating_sub(since.0)).unwrap_or(0);
        if waits.is_empty() && j.wait_since.is_some_and(|t| waited(t) >= grace) {
            j.ready_frame = Some(frame);
            j.wait_since = None;
            waits = list(frame);
        }
        if waits.is_empty() {
            return false;
        }
        let since = *j.wait_since.get_or_insert(now);
        j.since = now;
        if waited(since) < grace {
            return true;
        }
        if waits.iter().any(|m| !j.waiting_told.contains(m)) {
            self.notices.push(waiting_for(key, &waits));
            j.waiting_sent = None;
        }
        j.waiting_told = waits.clone();
        if j.waiting_sent.is_none_or(|t| waited(t) >= every) {
            j.waiting_sent = Some(now);
            self.acts.push(Act::Send(key, AppMsg::JoinWaiting(waits)));
        }
        true
    }

    /// Whether a join this machine admitted is in flight: its `Leave` waits (app.md 4, "A quit during a join").
    pub fn holds_leave(&self) -> bool {
        self.join.as_ref().is_some_and(|j| j.step >= Step::Admitted && !j.failed)
    }

    /// Whether a join this machine admits is past the joiner's first ready and not yet over (failed after its `Admit`
    /// included, since the joiner may still come in): pe-api then answers a script commit `unavailable` (app.md 4, "A
    /// world with scripts"), so the joiner's build of the world's scripts can't fall behind.
    pub fn holds_script_commits(&self) -> bool {
        self.join.as_ref().is_some_and(|j| j.clocked || j.step >= Step::Ready)
    }

    /// Whether `pin` names this epoch and these members.
    fn holds(&self, pin: Option<Pin>, members: &[MemberKey], epoch: u64) -> bool {
        pin.is_some_and(|p| p.epoch == epoch && pe_agree::core::members_hash(self.line, epoch, members).0 == p.members)
    }

    /// `key`'s join's pin still holds (its own: an invite's, or a join by address's).
    fn join_pin_holds(&self, key: MemberKey, members: &[MemberKey], epoch: u64) -> bool {
        self.find(key).is_some_and(|j| self.holds(j.pin, members, epoch))
    }

    fn expired(&self) -> bool {
        self.invite.expiry_unix_s < crate::net::unix_now()
    }

    /// A reply a person pasted: take it if it answers this invite, names nobody in the session, and no join is in
    /// flight; the console says why otherwise.
    pub(crate) fn on_reply(&mut self, reply: Reply, members: &[MemberKey], epoch: u64, now: HostTime) {
        let key = MemberKey(reply.key);
        let refused = if self.spent.contains(&reply.invite_id) {
            Some("That reply code answers an invite already used: give them the new one.".to_string())
        } else if reply.invite_id != self.invite.id || self.invite.key != self.me.0 {
            Some("That reply code answers another invite.".to_string())
        } else if self.expired() {
            Some("The invite has expired: start a new session to invite someone.".to_string())
        } else if key == self.me || key == DEV_MEMBER || members.contains(&key) {
            Some(format!("{} is in this session already.", capitalized(player(key))))
        } else if members.len() >= crate::address::MAX_PLAYERS {
            Some(format!("That reply code can't be used: {}.", crate::address::FULL))
        } else if self.not_admin() {
            Some(format!("That reply code can't be used: {NOT_ADMIN}."))
        } else if let Some(k) = self.invite_bound.or_else(|| self.find(key).map(|j| j.key)) {
            Some(format!("{} is joining; paste the next reply code once that join ends.", capitalized(player(k))))
        } else {
            self.invite_refusal(key).map(|why| format!("That reply code can't be used: {why}."))
        };
        if let Some(why) = refused {
            self.stats.replies_refused += 1;
            self.notices.push(why);
            return;
        }
        self.stats.replies += 1;
        self.acts.push(Act::TakeReply(reply));
        self.invite_bound = Some(key);
        let pin = Some(self.pin_now(members, epoch));
        self.builders.insert(key, Join::new(key, Role::Joiner.perms(), pin, now));
        // The joiner dialled when it printed its reply code, so its hello may be here already.
        if self.held.remove(&key).is_some() {
            self.welcome(key, now);
        }
    }

    /// Welcome the joiner, on every connection its hello comes on: one may be its early dial, already closed, and
    /// the next the inviter's own (pe-net keeps one of them).
    fn welcome(&mut self, key: MemberKey, now: HostTime) {
        let Some(j) = self.find_mut(key) else { return };
        if j.step == Step::Dialing {
            j.step = Step::Welcomed;
            j.since = now;
            self.stats.welcomed += 1;
        }
        self.acts.push(Act::Welcome(key));
    }

    /// A join request from a key that isn't a member: `true` if the inviter took it (welcomed it, holds it
    /// undecided while the invite is open and no join is in flight, or refused it itself, saying why); `false`
    /// refuses it, "not admitted". A hello whose `token` is this invite's id starts the join at once, as a pasted reply
    /// would (invite-only, the user's ruling): the invite is the ticket. It is single-use: it binds to the first key
    /// that uses it ([`INVITE_TAKEN`] for any other), and once that key is a member, or its join fails before its
    /// `Admit`, its id is spent ([`INVITE_USED`]) and a fresh invite replaces it. It works whatever epoch it was made in: the welcome names the session as it is
    /// (joins at n >= 3, the coordinator's ruling 11-28). A hello without it (an older build, or a joiner's dial to
    /// the members, which the hook takes once introduced) is held for a reply, the fallback. Its joiner builds
    /// the world's scripts before its `JoinReady` ([`Inviter::offer_scripts`]).
    ///
    /// A hello whose token is a live ticket of this session's status card (M2, `crate::address`) is a join by address
    /// ([`Inviter::on_address_join`]), decided before any of this.
    pub fn on_join_request(
        &mut self,
        peer: MemberKey,
        token: &[u8],
        from: Option<std::net::SocketAddr>,
        members: &[MemberKey],
        epoch: u64,
        now: HostTime,
    ) -> bool {
        // A member without an admin grant lets nobody in (piece A): a member's own key goes on to its own answer.
        if self.not_admin() && peer != DEV_MEMBER && peer != self.me && !members.contains(&peer) {
            self.acts.push(Act::Refuse(peer, refusal(NOT_ADMIN)));
            self.notices.push(couldnt_join(peer, NOT_ADMIN));
            return true;
        }
        if self.find(peer).is_none()
            && peer != DEV_MEMBER
            && peer != self.me
            && !members.contains(&peer)
            && self.address.as_ref().is_some_and(|a| a.takes(token, crate::net::unix_now()))
        {
            return self.on_address_join(peer, from, members, epoch, now);
        }
        match self.find(peer).map(|j| (j.failed, j.step)) {
            Some((false, step)) => {
                if step <= Step::Welcomed && !self.join_pin_holds(peer, members, epoch) {
                    let why = self.moved_pin(peer);
                    self.fail_key(peer, why, members, now);
                } else {
                    self.welcome(peer, now);
                }
                true
            }
            Some((true, _)) => false,
            // A member's own key: it dropped and came back (a relaunch by the invite), so it says why first, whichever
            // invite it dials with.
            None if peer != self.me && peer != DEV_MEMBER && members.contains(&peer) => {
                self.acts.push(Act::Refuse(peer, refusal(BACK_AFTER_DROP)));
                self.notices.push(couldnt_join(peer, BACK_AFTER_DROP));
                true
            }
            // Another invite's id: one of this key's earlier sessions (a relaunch, a restart). No reply can let it in,
            // since a reply to another invite is refused, so it is refused at once, saying why (@design-reviewer's M1
            // on e7dff1eb). Every build's dial sends its invite's id; an empty token is held for a reply.
            // Expired between B's dial and here (or B's clock behind A's): say so, rather than "not admitted"
            // (@engine-architect's L1 on e7dff1eb).
            None if self.expired() && peer != DEV_MEMBER => {
                self.acts.push(Act::Refuse(peer, refusal(INVITE_EXPIRED)));
                self.notices.push(couldnt_join(peer, INVITE_EXPIRED));
                true
            }
            // One of this session's invites already used (joins at n >= 3): there is a new one to ask for.
            None if peer != DEV_MEMBER && <[u8; 8]>::try_from(token).is_ok_and(|t| self.spent.contains(&t)) => {
                self.acts.push(Act::Refuse(peer, refusal(INVITE_USED)));
                self.notices.push(couldnt_join(peer, INVITE_USED));
                true
            }
            None if !self.expired() && peer != DEV_MEMBER && !token.is_empty() && token != self.invite.id => {
                let why = stale_invite(self.me);
                self.acts.push(Act::Refuse(peer, refusal(&why)));
                self.notices.push(couldnt_join(peer, &why));
                true
            }
            // The invite is bound to another key's join: a hello without it waits for that join to end; one with it is
            // told the invite is taken (next).
            None if self.invite_bound.is_some() && token.is_empty() => false,
            None if !self.expired() && peer != DEV_MEMBER => {
                if token != self.invite.id {
                    self.held.insert(peer, now);
                } else if let Some(why) = self.invite_refusal(peer).or(
                    // MAX_PLAYERS already (B5): as by address.
                    (members.len() >= crate::address::MAX_PLAYERS).then_some(crate::address::FULL),
                ) {
                    self.acts.push(Act::Refuse(peer, refusal(why)));
                    self.notices.push(couldnt_join(peer, why));
                } else {
                    // The invite binds to this key until its `Admit` is final; the welcome names the session as it is
                    // now, whatever epoch the invite was made in (the coordinator's ruling 11-28).
                    self.stats.by_invite += 1;
                    self.notices.push(joining_by_invite(peer));
                    self.invite_bound = Some(peer);
                    let pin = Some(self.pin_now(members, epoch));
                    self.builders.insert(peer, Join::new(peer, Role::Joiner.perms(), pin, now));
                    self.welcome(peer, now);
                }
                true
            }
            None => false,
        }
    }

    /// A join by address (M2, C14): a hello with a live ticket, admitted at once as an admin while the world is
    /// visible to `from`; refused, saying why, when it isn't or the session is full (B5). Its joiner builds the
    /// world's scripts first, as one by invite does.
    fn on_address_join(
        &mut self,
        peer: MemberKey,
        from: Option<std::net::SocketAddr>,
        members: &[MemberKey],
        epoch: u64,
        now: HostTime,
    ) -> bool {
        let Some(a) = &self.address else { return false };
        let visibility = a.visibility();
        let pin = a.pin(epoch, members);
        let why = if visibility == pe_world::components::Visibility::Closed {
            Some(crate::address::NOT_OPEN)
        } else if !crate::address::admits(visibility, from) {
            Some(crate::address::LAN_ONLY)
        } else if members.len() >= crate::address::MAX_PLAYERS {
            Some(crate::address::FULL)
        } else if self.builders.values().filter(|j| j.by_address).count() >= MAX_ADDRESS_BUILDERS
            || from.is_some_and(|f| self.builders.values().any(|j| j.source == Some(source_of(f.ip()))))
        {
            Some(BUSY)
        } else {
            None
        };
        if let Some(why) = why {
            self.stats.by_address_refused += 1;
            self.acts.push(Act::Refuse(peer, refusal(why)));
            self.notices.push(couldnt_join(peer, why));
            return true;
        }
        self.stats.by_address += 1;
        self.notices.push(joining_by_address(peer));
        let mut j = Join::new(peer, Role::Joiner.perms(), Some(pin), now);
        (j.source, j.by_address) = (from.map(|f| source_of(f.ip())), true);
        self.builders.insert(peer, j);
        self.welcome(peer, now);
        true
    }

    /// One of pe-app's messages from `from`.
    pub fn on_message(&mut self, from: MemberKey, msg: AppMsg, members: &[MemberKey], now: HostTime) {
        if let Some(j) = &mut self.join
            && j.key == from
        {
            // A join that failed after its `Admit` may still come in: its import is what "joined after all" waits for.
            if j.failed {
                if msg == AppMsg::JoinImported && j.step >= Step::Admitted {
                    j.step = Step::Imported;
                }
                return;
            }
            // The joiner holding the slot: every step from here is bounded by `T_join`, a newer version's build
            // included ([`Inviter::take_entry`]), so a `JoinBuilding` no longer holds its clock.
            match (msg, j.step) {
                (AppMsg::JoinReady, Step::Welcomed) if j.sent.is_some() => {
                    j.step = Step::Ready;
                    j.since = now;
                    self.entry = Some(Admit::new(from, j.perms).encode().to_vec());
                }
                (AppMsg::JoinCantBuild { label, .. }, Step::Welcomed) if j.sent.is_some() => {
                    self.fail_key(from, &couldnt_build(&label), members, now);
                }
                (AppMsg::JoinImported, Step::Started) => {
                    j.step = Step::Imported;
                    j.since = now;
                }
                _ => {}
            }
            return;
        }
        let slot_taken = self.join.is_some();
        let Some(j) = self.builders.get_mut(&from) else {
            // A `JoinReady` from a key that isn't building here (dropped, failed, or never welcomed): refused, never a
            // fresh claim on the slot.
            if msg == AppMsg::JoinReady && from != self.me && !members.contains(&from) {
                self.acts.push(Act::Refuse(from, refusal(NOT_JOINING)));
            }
            return;
        };
        if j.failed {
            return;
        }
        match (msg, j.step) {
            // Ready only after the scripts went: the joiner built what it was sent. It takes the slot if it is free,
            // and is told to ask again otherwise; asking keeps its join alive meanwhile.
            (AppMsg::JoinReady, Step::Welcomed) if j.sent.is_some() && slot_taken => {
                j.since = now;
                self.acts.push(Act::Send(from, AppMsg::JoinBusy));
            }
            (AppMsg::JoinReady, Step::Welcomed) if j.sent.is_some() => {
                j.step = Step::Ready;
                j.since = now;
                j.clocked = true;
                self.entry = Some(Admit::new(from, j.perms).encode().to_vec());
                self.join = self.builders.remove(&from);
                // The joiner's clock is ready, and the members it converged on are running: only now does it count
                // among this machine's clock members (transport.md 5.4, @design-reviewer's Low 3).
                self.acts.push(Act::ClockMembers(self.clock(members)));
            }
            // Still building: a slow build has no limit while the joiner says so (@coordinator-opus's ruling for joins,
            // after the user's slow-build ruling; app.md 4), but only
            // for the batch it was sent: one of at least one script, with that count, not yet done. Anything else is
            // ignored, so the join's clock runs on (@shader-reviewer's M1).
            (AppMsg::JoinBuilding { done, total }, Step::Welcomed)
                if j.sent.is_some() && j.batch > 0 && total == j.batch && done < total =>
            {
                j.since = now;
                if !j.building_told && done < total {
                    j.building_told = true;
                    self.notices.push(building(from, total));
                }
            }
            (AppMsg::JoinCantBuild { label, .. }, Step::Welcomed) if j.sent.is_some() => {
                self.fail_key(from, &couldnt_build(&label), members, now);
            }
            _ => {}
        }
    }

    /// What became of the `Admit` [`Inviter::take_entry`] handed over.
    pub fn entry_written(&mut self, written: Result<(), SubmitError>, members: &[MemberKey], now: HostTime) {
        let Some(j) = &mut self.join else { return };
        if j.step != Step::Ready {
            return;
        }
        match written {
            Ok(()) => {
                j.step = Step::Admitted;
                j.since = now;
                self.stats.admitted += 1;
                self.notices.push(joining(j.key));
            }
            Err(e) => self.fail(&format!("agreement refused the Admit ({e:?})"), members, now),
        }
    }

    /// A joiner's link came up (pe-net's `LinkUp`).
    pub fn on_link_up(&mut self, peer: MemberKey) {
        if let Some(j) = self.find_mut(peer) {
            j.up = true;
        }
    }

    /// A joiner's link went down: its join past its welcome fails at once, in the slot or building, if that link had
    /// come up. pe-net reports the close of a dial that never came up too: one it closed after `T_welcome` while this
    /// machine stood still (a hitch, a slow frame) with the joiner's hello unread. The joiner dials again, and that
    /// close can come after this machine has read the hello and welcomed it; it isn't the joiner's link, which is the
    /// redial's, welcomed in turn ([`Inviter::on_join_request`]). A welcomed joiner whose link never comes up fails
    /// on `T_join`.
    pub fn on_link_down(&mut self, peer: MemberKey, members: &[MemberKey], now: HostTime) {
        if self.find(peer).is_some_and(|j| j.up && j.step >= Step::Welcomed) {
            self.fail_key(peer, "their connection closed", members, now);
        }
    }

    /// Once a tick: the replies pasted since, E becoming final, the new epoch's first final cut, and `T_join`.
    ///
    /// `verified` is the cut this machine's state is verified at (pe-diverge's Cv). E's start goes out only once it is
    /// E: the joiner fetches E's state from this machine, and pe-diverge serves only a root it verified, answering
    /// `NotHeld` before then, which would fail a join whose one source this is. A replica still catching up after
    /// the start (500 balls built, then stepped) verifies E a little after agreement makes it final (the first
    /// two-process demo, 2026-11-18).
    pub fn on_tick(&mut self, agree: &dyn Agreement, verified: Option<CutRef>, now: HostTime) {
        let at = AgreeAt {
            members: agree.members(),
            epoch: agree.epoch(),
            final_height: agree.stats().final_height,
            final_cut: agree.final_cut().map(|fc| fc.cut.at),
        };
        self.tick(&at, verified, &|| agree.epoch_start(), now);
    }

    /// [`Inviter::on_tick`] on what it reads of agreement: `start` is S3's `epoch_start`, asked only when needed.
    pub(crate) fn tick(
        &mut self,
        at: &AgreeAt,
        verified: Option<CutRef>,
        start: &dyn Fn() -> Option<Vec<u8>>,
        now: HostTime,
    ) {
        self.tick_steps(at, verified, start, now);
        // At the tick's end, whichever step returned: the invite as the tick left it (a join that just ended included).
        self.publish(&at.members);
    }

    /// [`Inviter::tick`]'s steps.
    fn tick_steps(
        &mut self,
        at: &AgreeAt,
        verified: Option<CutRef>,
        start: &dyn Fn() -> Option<Vec<u8>>,
        now: HostTime,
    ) {
        let (members, epoch, final_height) = (&at.members[..], at.epoch, at.final_height);
        while let Ok(reply) = self.replies.try_recv() {
            self.on_reply(reply, members, epoch, now);
        }
        let held = i64::try_from(HELD.as_nanos()).unwrap_or(i64::MAX);
        self.held.retain(|_, at| now.0.saturating_sub(at.0) < held);
        // Each epoch's members, for a `JoinStart`'s `ended`.
        if self.epochs.get(&epoch).is_none_or(|m| m[..] != *members) {
            self.epochs.insert(epoch, members.to_vec());
            while self.epochs.len() > EPOCHS_KEPT {
                self.epochs.pop_first();
            }
        }
        // A builder's `T_join` runs from its last step, its scripts sent, or its last `JoinBuilding` or `JoinReady`.
        let ns = self.t_join.load(Ordering::Relaxed);
        let t_join = i64::try_from(ns).unwrap_or(i64::MAX);
        let stalled: Vec<MemberKey> = (self.builders.values())
            .filter(|j| !j.failed && now.0.saturating_sub(j.since.0) > t_join)
            .map(|j| j.key)
            .collect();
        for key in stalled {
            let why = format!("the join took no step for {} s", Duration::from_nanos(ns).as_secs());
            self.fail_key(key, &why, members, now);
        }
        // Builders are welcomed side by side, each pinned to the session as it was then; once another joiner is
        // admitted (or anyone leaves) a pin no longer holds, and the join fails before its `Admit`, where it costs
        // nothing (@shader-reviewer's M1). A joiner by address dials again with the new card, its builds kept.
        let stale: Vec<(MemberKey, &'static str)> =
            (self.join.iter().filter(|j| j.step < Step::Ready || self.entry.is_some()))
                .chain(self.builders.values())
                .filter(|j| !j.failed && j.step <= Step::Ready && !self.holds(j.pin, members, epoch))
                .map(|j| (j.key, self.moved_pin(j.key)))
                .collect();
        for (key, why) in stale {
            self.fail_key(key, why, members, now);
        }
        let Some(j) = &mut self.join else { return };
        if members.contains(&j.key) {
            j.was_member = true;
        } else if j.was_member {
            // The joiner was a member and no longer is (it failed after its `Admit`, then was removed for silence, or
            // left): its import can't come, so the join ends here, and at n >= 3 the session lives on. Without this
            // every later join waits for it (one at a time), for the rest of the session (@engine-architect).
            let key = j.key;
            self.notices.push(left_mid_join(key));
            self.join = None;
            if self.invite_bound == Some(key) {
                self.rotate(members, epoch, "the last one's player left");
            }
            return;
        }
        if j.step == Step::Admitted
            && members.contains(&j.key)
            && let Some(e) = at.final_cut
            && verified == Some(e)
        {
            // E, the cut that makes the `Admit` effective, is final here, and this machine's state is verified there.
            j.e_height = Some(final_height);
            // The members of the epoch that ended at E, as this machine saw them: the joiner checks E's certificate
            // against them (app.md 4, "An invite after the players changed").
            let start = start();
            let ended = start
                .as_ref()
                .and_then(|s| pe_agree::codec::decode_start(s).ok())
                .and_then(|s| self.epochs.get(&s.epoch).cloned());
            match (start, ended) {
                (Some(start), Some(ended)) if start.len() + 32 * ended.len() <= max_start_len() => {
                    j.step = Step::Started;
                    j.since = now;
                    self.stats.started += 1;
                    if let Some(e) = at.final_cut {
                        self.acts.push(Act::ExpectJoin(j.key, e));
                    }
                    self.acts.push(Act::Send(j.key, AppMsg::JoinStart { start, ended }));
                }
                (start, ended) => {
                    let key = j.key;
                    let why = match (start, ended) {
                        (Some(s), Some(_)) => {
                            format!("the start record ({} bytes) is too large for a message", s.len())
                        }
                        (Some(_), None) => "this machine didn't see the members of the epoch that ended".into(),
                        (None, _) => "this machine no longer held the epoch's certified cut".into(),
                    };
                    self.fail(&why, members, now);
                    self.acts.push(Act::Refuse(key, refusal(&why)));
                    return;
                }
            }
        }
        let Some(j) = &mut self.join else { return };
        // The joiner holds E's state: the first final cut after that is the new epoch's with the joiner in it. At n = 2
        // it needs the joiner's vote; at n >= 3 the others reach a quorum without it, so a cut above E alone isn't it.
        if j.step == Step::Imported && j.imported_height.is_none() {
            j.imported_height = Some(final_height.max(j.e_height.unwrap_or(0)));
        }
        if let Some(e) = j.imported_height
            && final_height > e
        {
            // A final cut after the joiner's import: it is in. Its invite is spent only now, and a fresh one replaces
            // it: a fresh invite made while this join still ran would be refused, one join at a time (load widened
            // that window in the four-player test).
            self.notices.push(if j.failed { joined_after_all(j.key) } else { joined(j.key) });
            self.stats.joined += 1;
            let key = j.key;
            self.join = None;
            if self.invite_bound == Some(key) {
                self.rotate(members, epoch, "the last one was used");
            }
            return;
        }
        let ns = self.t_join.load(Ordering::Relaxed);
        let t_join = i64::try_from(ns).unwrap_or(i64::MAX);
        if !j.failed && now.0.saturating_sub(j.since.0) > t_join {
            let why = match j.awaiting_since {
                Some(_) => format!(
                    "their earlier departure didn't reach the world in {} s",
                    Duration::from_nanos(ns.saturating_mul(DEPARTURE_WAIT + 1)).as_secs()
                ),
                None => format!("the join took no step for {} s", Duration::from_nanos(ns).as_secs()),
            };
            self.fail(&why, members, now);
        }
    }

    /// The join failed (module doc). Before its `Admit`: the joiner's link closes, the clock's members are set back,
    /// and another reply may come. After it: the session can't confirm changes until the new epoch's first cut is
    /// final, which ends the join after all.
    fn fail(&mut self, why: &str, members: &[MemberKey], _now: HostTime) {
        let Some(j) = &mut self.join else { return };
        if j.failed {
            return;
        }
        self.stats.failed += 1;
        if j.step >= Step::Admitted {
            j.failed = true;
            self.notices.push(join_failed(j.key));
            return;
        }
        let (key, clocked) = (j.key, j.clocked);
        self.entry = None;
        self.join = None;
        // The refusal first, so the joiner hears why: a list without it, first, would close its link as a removal
        // (code 9, M2 F6 A) and the reason would never arrive.
        self.acts.push(Act::Refuse(key, refusal(why)));
        if clocked {
            self.acts.push(Act::ClockMembers(self.clock(members)));
        }
        self.notices.push(couldnt_join(key, why));
        self.invite_after_failure(key, why, members);
    }

    /// Why `key`'s join fails when its pin no longer holds: [`GOT_IN_FIRST`] for the invite's friend, whose invite
    /// stays live, else [`PLAYERS_CHANGED`].
    fn moved_pin(&self, key: MemberKey) -> &'static str {
        if self.invite_bound == Some(key) { GOT_IN_FIRST } else { PLAYERS_CHANGED }
    }

    /// The invite after `key`'s join failed before its `Admit`: if it was bound to `key`, spent and renewed, unless
    /// another player's `Admit` or departure caused the failure ([`GOT_IN_FIRST`]): then it is only unbound.
    fn invite_after_failure(&mut self, key: MemberKey, why: &str, members: &[MemberKey]) {
        if self.invite_bound != Some(key) {
            return;
        }
        if why == GOT_IN_FIRST {
            self.invite_bound = None;
        } else {
            self.rotate_after_failure(members);
        }
    }

    /// A fresh invite after the bound one's join failed before its `Admit`, for the session as this machine last
    /// ticked it: that failure changed nothing.
    fn rotate_after_failure(&mut self, members: &[MemberKey]) {
        let epoch = self.epochs.last_key_value().map_or(self.invite.pin.map_or(0, |p| p.epoch), |(e, _)| *e);
        self.rotate(members, epoch, "the last one's join failed");
    }

    /// `key`'s join failed, in the slot ([`Inviter::fail`]) or building: a builder's link closes, saying why, and
    /// its place goes.
    fn fail_key(&mut self, key: MemberKey, why: &str, members: &[MemberKey], now: HostTime) {
        if self.join.as_ref().is_some_and(|j| j.key == key) {
            return self.fail(why, members, now);
        }
        let Some(j) = self.builders.remove(&key) else { return };
        self.stats.failed += 1;
        // The refusal first, as in `fail`.
        self.acts.push(Act::Refuse(key, refusal(why)));
        if j.clocked {
            self.acts.push(Act::ClockMembers(self.clock(members)));
        }
        self.notices.push(couldnt_join(key, why));
        // The invite was bound to this key, whose join won't reach its `Admit`: it is spent, so a leaked copy stays
        // dead, and a fresh one lets the next player in (the coordinator's ruling on @engine-architect's M1), unless
        // another player got in first.
        self.invite_after_failure(key, why, members);
    }
}

fn refusal(why: &str) -> Refusal {
    Refusal { code: CloseCode::NotAdmitted, detail: format!("not admitted: {why}") }
}

/// The inviter's console, from the `Admit` on (app.md 4).
pub fn joining(m: MemberKey) -> String {
    format!("{} is joining…", capitalized(player(m)))
}

/// The inviter's console, once the joiner says it is building the world's scripts (app.md 4).
pub fn building(m: MemberKey, total: u32) -> String {
    let scripts = if total == 1 { "script" } else { "scripts" };
    format!("{} is building this world's {total} {scripts} before joining…", capitalized(player(m)))
}

/// The inviter's console, while a player agreement removed for silence waits for the world to follow before its
/// `Admit` goes (S3 v1.14).
pub fn rejoining(m: MemberKey) -> String {
    format!("{} is rejoining…", capitalized(player(m)))
}

/// The inviter's console, while `m`'s `Admit` waits for members it hasn't heard enough from (v0.1.3's join guard).
pub fn waiting_for(m: MemberKey, waits: &[MemberKey]) -> String {
    let names: Vec<String> = waits.iter().map(|w| player(*w)).collect();
    format!("{} is joining; waiting for {}…", capitalized(player(m)), names.join(", "))
}

/// The joiner's console, while its `Admit` waits for members `ms` ([`AppMsg::JoinWaiting`]). After its ready the
/// join can't be cancelled, so the line says how to stop waiting (@fable-reviewer's L2).
pub fn joiner_waiting_for(ms: &[MemberKey]) -> String {
    let names: Vec<String> = ms.iter().map(|m| player(*m)).collect();
    format!("Waiting for {} to be heard from before joining (quit to stop waiting)…", names.join(", "))
}

/// The inviter's console, when a join fails before its `Admit`: nothing is lost.
pub fn couldnt_join(m: MemberKey, why: &str) -> String {
    format!("{} couldn't join: {why}.", capitalized(player(m)))
}

/// The inviter's console, when a join fails after its `Admit` (app.md 4).
pub fn join_failed(m: MemberKey) -> String {
    format!("{} couldn't join. This session can't confirm changes any more: start a new one.", capitalized(player(m)))
}

/// Why a hello with another invite's id is refused: the invite is from an earlier session of the inviter's.
pub fn stale_invite(inviter: MemberKey) -> String {
    format!("this invite is from an earlier session of {}'s: ask them for a new one", player(inviter))
}

/// Whether a console line is the inviter's news of a join (for the status line).
pub fn is_join_news(line: &str) -> bool {
    line.ends_with(" is joining with your invite…")
        || line.ends_with(" is joining by your address…")
        || line.ends_with(" joined the session.")
}

/// The inviter's console when a join by address starts (M2).
pub fn joining_by_address(m: MemberKey) -> String {
    format!("{} is joining by your address…", capitalized(player(m)))
}

/// The inviter's console when a hello with the invite starts a join.
pub fn joining_by_invite(m: MemberKey) -> String {
    format!("{} is joining with your invite…", capitalized(player(m)))
}

/// The inviter's console, at the new epoch's first final cut.
pub fn joined(m: MemberKey) -> String {
    format!("{} joined the session.", capitalized(player(m)))
}

/// The joiner's console while its import runs (app.md 4: pe-api answers not-ready until the replica reaches the
/// present).
pub fn joining_here() -> String {
    "Joining the session…".into()
}

/// The joiner's console once it holds E's state: it simulates on to the present, then votes.
pub fn imported_here() -> String {
    "Joined: catching up to the present.".into()
}

/// The joiner's console while its held start waits for the build service to load the world's scripts (app.md 4).
pub fn loading_scripts_here() -> String {
    "Joining: loading this world's scripts before stepping…".into()
}

/// The joiner's status line in the window, from the join's start until its replica first reaches the present (the
/// import, then the catch-up; render.md 8.1's status line).
pub fn catching_up_status() -> String {
    "Joining: catching up…".into()
}

/// The joiner's console when its import failed: it quits.
pub fn couldnt_join_here(why: &str) -> String {
    format!("Couldn't join the session: {why}.")
}

/// The inviter's console, when that cut is final after the join had failed (app.md 4).
pub fn joined_after_all(m: MemberKey) -> String {
    format!("{} joined after all; changes are confirmed again.", capitalized(player(m)))
}

/// The inviter's console, when a joiner that was a member leaves the members before its join finished.
pub fn left_mid_join(m: MemberKey) -> String {
    format!("{} left before their join finished; you can invite someone else.", capitalized(player(m)))
}

/// Tests only: an inviter on `me` whose join of `joiner` holds the slot with its `Admit` ready to go (sim.rs's join
/// guard row drives it as [`crate::net::MemberHook`] does).
#[cfg(test)]
pub(crate) fn ready_inviter_for_tests(me: MemberKey, line: LineId, joiner: MemberKey, now: HostTime) -> Inviter {
    let invite = Invite {
        id: [4; 8],
        key: me.0,
        expiry_unix_s: crate::net::unix_now() + 600,
        addrs: vec!["127.0.0.1:1".parse().expect("an address")],
        pin: None,
    };
    let (_, replies) = std::sync::mpsc::channel();
    let mut inv = Inviter::new(me, line, invite, replies, T_JOIN);
    inv.set_admins(Some(&[me]), &[me], now);
    let mut j = Join::new(joiner, Role::Joiner.perms(), None, now);
    j.step = Step::Ready;
    inv.join = Some(j);
    inv.entry = Some(Admit::new(joiner, Role::Joiner.perms()).encode().to_vec());
    inv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pe_app_s_messages_round_trip_and_pe_agree_never_reads_them() {
        let script = JoinScript {
            v: Hash([1; 32]),
            module: Hash([2; 32]),
            label: "a1b2c3d4".into(),
            archive: vec![9; 300].into(),
        };
        for m in [
            AppMsg::JoinReady,
            AppMsg::JoinStart { start: vec![1, 2, 3], ended: vec![A, B] },
            AppMsg::JoinStart { start: Vec::new(), ended: Vec::new() },
            AppMsg::JoinImported,
            AppMsg::JoinScript(script.clone()),
            AppMsg::JoinScript(JoinScript { archive: Vec::new().into(), label: String::new(), ..script }),
            AppMsg::JoinScripts(7),
            AppMsg::JoinBuilding { done: 1, total: 2 },
            AppMsg::JoinCantBuild { label: "a1b2c3d4".into(), reason: "Compile".into() },
            AppMsg::JoinBusy,
            AppMsg::JoinWaiting(vec![B]),
            AppMsg::JoinWaiting(vec![A, B]),
            AppMsg::JoinWaiting(Vec::new()),
        ] {
            let bytes = m.encode();
            assert_eq!(AppMsg::decode(&bytes), Some(Some(m.clone())));
            // pe-agree's wire tags are single bytes from 1: the tag's first byte is none of them.
            assert!(pe_agree::codec::decode(&bytes).is_err(), "pe-agree reads {m:?}");
        }
        assert_eq!(AppMsg::decode(b"pe.app/\x0a"), Some(None), "the tag, then no message this build knows");
        assert_eq!(AppMsg::decode(b"pe.app/\x09\x01short"), Some(None), "a JoinWaiting whose key isn't 32 bytes");
        assert_eq!(AppMsg::decode(b"pe.app/\x09"), Some(None), "a JoinWaiting without its count");
        assert_eq!(AppMsg::decode(b"pe.app/\x05\x01\x00"), Some(None), "a JoinScripts count cut short");
        assert_eq!(AppMsg::decode(b"pe.app/\x02\x05\x00"), Some(None), "a start naming more keys than it carries");
        assert_eq!(AppMsg::decode(b"pe.app/\x08x"), Some(None), "JoinBusy carries nothing");
        assert_eq!(AppMsg::decode(b"pe.app/\x01x"), Some(None), "JoinReady carries nothing");
        assert_eq!(AppMsg::decode(b"pe.app/\x04short"), Some(None), "a JoinScript cut short");
        assert_eq!(AppMsg::decode(b"pe.app/\x06\x01\x00\x00\x00"), Some(None), "a JoinBuilding cut short");
        assert_eq!(AppMsg::decode(&[2, 0, 0]), None, "not pe-app's");
    }

    const A: MemberKey = MemberKey([0xa1; 32]);
    const B: MemberKey = MemberKey([0x0b; 32]);
    const LINE: LineId = LineId(pe_seams::Hash([9; 32]));
    const T0: HostTime = HostTime(1_000_000_000);

    /// A's inviter in epoch 0, A alone, with B's reply to its invite.
    /// `k`'s join, building, moved into the join slot at `step`, as its `JoinReady` and later steps would.
    fn slotted(inv: &mut Inviter, k: MemberKey, step: Step) {
        let mut j = inv.builders.remove(&k).expect("building");
        j.step = step;
        inv.join = Some(j);
    }

    fn inviter() -> (Inviter, Reply) {
        let pin = pe_net_crypto::identity::Pin { epoch: 0, members: pe_agree::core::members_hash(LINE, 0, &[A]).0 };
        let invite = Invite {
            id: [4; 8],
            key: A.0,
            expiry_unix_s: crate::net::unix_now() + 600,
            addrs: vec!["127.0.0.1:1".parse().unwrap()],
            pin: Some(pin),
        };
        let reply = Reply { invite_id: invite.id, key: B.0, addrs: vec!["127.0.0.1:2".parse().unwrap()] };
        let (_, replies) = std::sync::mpsc::channel();
        let mut inv = Inviter::new(A, LINE, invite, replies, T_JOIN);
        // A holds an admin grant, as every member does today (piece A: no `Admit` is handed out without one).
        inv.set_admins(Some(&[A]), &[A], T0);
        (inv, reply)
    }

    /// The published invite says when no friend can use it (the 'session full' follow-up). While B's join holds it, it
    /// is in use, through the end of B's join: B a member, then imported, then a final cut. Only then is it spent and a
    /// fresh one made, so no friend can be refused with a fresh invite while B's join still runs. At MAX_PLAYERS it is
    /// "full", and a hello or a reply with it is refused so, as by address (B5). While a join it isn't bound to runs
    /// (by address) in the join slot, it is busy, and a hello with it builds beside that join.
    #[test]
    fn the_published_invite_says_when_it_is_in_use_or_the_session_is_full() {
        let slot: InviteNow = Default::default();
        let (inv, reply) = inviter();
        let mut inv = inv.with_invite_slot(slot.clone());
        let now = || slot.lock().unwrap().clone().expect("published");
        let at = |members: Vec<MemberKey>, h: u64| AgreeAt { members, epoch: 1, final_height: h, final_cut: None };
        let none = || None;
        assert_eq!((now().unavailable, now().busy), (None, false), "a fresh session's invite is usable");
        let first = now().invite.id;
        // B's join binds the invite: in use, even once B is a member, until B's join ends.
        assert!(inv.on_join_request(B, &first, None, &[A], 1, T0));
        inv.tick(&at(vec![A], 1), None, &none, T0);
        assert_eq!(now().unavailable, Some(INVITE_IN_USE));
        slotted(&mut inv, B, Step::Admitted);
        inv.tick(&at(vec![A, B], 1), None, &none, T0);
        assert_eq!((now().invite.id, now().unavailable), (first, Some(INVITE_IN_USE)), "B is a member, still joining");
        let e = MemberKey([0x0e; 32]);
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(e, &first, None, &[A, B], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(e, refusal(INVITE_TAKEN))], "B's join still holds it");
        // B imports, then a final cut: B is in, the invite is spent, and the fresh one is usable at once.
        inv.join.as_mut().expect("B's join").step = Step::Imported;
        inv.tick(&at(vec![A, B], 2), None, &none, T0);
        assert_eq!(now().invite.id, first, "imported, not yet in");
        inv.tick(&at(vec![A, B], 3), None, &none, T0);
        assert_eq!(inv.join(), None, "B is in");
        assert_ne!(now().invite.id, first, "a fresh invite");
        assert_eq!((now().unavailable, now().busy), (None, false));
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(e, &first, None, &[A, B], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(e, refusal(INVITE_USED))], "the old one is used");
        // E's hello with the fresh invite starts E's join, which then holds it.
        assert!(inv.on_join_request(e, &now().invite.id, None, &[A, B], 1, T0));
        assert_eq!(inv.join(), Some((e, Step::Welcomed, false)), "the fresh invite lets E in");
        inv.tick(&at(vec![A, B], 3), None, &none, T0);
        assert_eq!(now().unavailable, Some(INVITE_IN_USE));
        // A join in the slot the invite isn't bound to (as by address): busy. A hello with the invite builds beside it
        // (the join slot follow-up), and binds the invite.
        inv.invite_bound = None;
        slotted(&mut inv, e, Step::Admitted);
        inv.tick(&at(vec![A, B], 3), None, &none, T0);
        assert_eq!((now().unavailable, now().busy), (None, true));
        let c = MemberKey([0x0c; 32]);
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(c, &now().invite.id, None, &[A, B], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(c)]);
        assert_eq!((inv.join_of(c), inv.invite_bound), (Some((Step::Welcomed, false)), Some(c)));
        inv.builders.clear();
        inv.invite_bound = None;
        // MAX_PLAYERS: full, and a hello or a reply with the invite is refused so; no join of C's starts.
        let mut full = vec![A, B];
        full.extend((2..crate::address::MAX_PLAYERS as u8).map(|i| MemberKey([0x20 + i; 32])));
        inv.tick(&at(full.clone(), 3), None, &none, T0);
        assert_eq!((now().unavailable, now().busy), (Some(crate::address::FULL), false));
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(c, &now().invite.id, None, &full, 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(crate::address::FULL))]);
        assert_eq!(inv.take_notices(), vec![couldnt_join(c, crate::address::FULL)]);
        inv.join = None;
        assert!(inv.on_join_request(c, &now().invite.id, None, &full, 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(crate::address::FULL))], "no join runs: full still");
        assert_eq!(inv.join(), None);
        let _ = inv.take_notices();
        let reply = Reply { invite_id: now().invite.id, key: c.0, ..reply };
        inv.on_reply(reply, &full, 1, T0);
        assert_eq!(inv.take_notices(), vec![format!("That reply code can't be used: {}.", crate::address::FULL)]);
        assert_eq!(inv.join(), None);
    }

    /// A joiner that fails after its `Admit` and is then removed (n >= 3: the others keep a quorum, and S3 removes it
    /// for silence) ends its join: the session isn't closed to joins for good, its invite rotates, and a fresh one lets
    /// E in (@engine-architect's finding on J). An `Admit` still in flight, B not yet a member, isn't a removal.
    #[test]
    fn a_joiner_removed_after_a_failed_admit_ends_its_join_and_frees_the_invite() {
        let slot: InviteNow = Default::default();
        let (inv, _) = inviter();
        let mut inv = inv.with_invite_slot(slot.clone());
        let now = || slot.lock().unwrap().clone().expect("published");
        let at = |members: Vec<MemberKey>, h: u64| AgreeAt { members, epoch: 1, final_height: h, final_cut: None };
        let none = || None;
        let (c, e) = (MemberKey([0x0c; 32]), MemberKey([0x0e; 32]));
        let first = now().invite.id;
        assert!(inv.on_join_request(B, &first, None, &[A, c], 1, T0));
        slotted(&mut inv, B, Step::Admitted);
        // Not yet a member (the Admit in flight): the join goes on.
        inv.tick(&at(vec![A, c], 1), None, &none, T0);
        assert_eq!(inv.join(), Some((B, Step::Admitted, false)));
        // A member, then its link closes: failed after its Admit, so the join waits for the epoch's cut.
        inv.tick(&at(vec![A, B, c], 2), None, &none, T0);
        inv.on_link_up(B);
        inv.on_link_down(B, &[A, B, c], T0);
        assert_eq!(inv.join(), Some((B, Step::Admitted, true)));
        assert_eq!(inv.take_notices().last(), Some(&join_failed(B)));
        inv.tick(&at(vec![A, B, c], 3), None, &none, T0);
        assert_eq!((now().invite.id, now().unavailable), (first, Some(INVITE_IN_USE)), "still B's");
        // Removed for silence: the join ends, the invite rotates, and E's hello with the fresh one is taken.
        inv.tick(&at(vec![A, c], 4), None, &none, T0);
        assert_eq!(inv.join(), None, "B's join ended");
        let notices = inv.take_notices();
        assert_eq!(notices.first(), Some(&left_mid_join(B)), "{notices:?}");
        assert_ne!(now().invite.id, first, "a fresh invite");
        assert_eq!((now().unavailable, now().busy), (None, false));
        let _ = inv.take_acts();
        assert!(inv.on_join_request(e, &now().invite.id, None, &[A, c], 1, T0));
        assert_eq!(inv.join(), Some((e, Step::Welcomed, false)), "the fresh invite lets E in");
    }

    /// Invite-only (the user's ruling): B's hello carrying the invite's id starts the join with no
    /// reply, and B's addresses come from the hello. A hello with another token, or none (an older build), is held for
    /// a reply as before. A third player's hello with the same id, once B is a member, is refused: single-use.
    #[test]
    fn a_hello_with_the_invite_s_id_starts_the_join_without_a_reply() {
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A], 0, T0));
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "welcomed at once");
        assert_eq!((inv.stats.by_invite, inv.stats.replies), (1, 0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)], "no dial of B's address: A needn't reach B");
        assert_eq!(inv.take_notices(), vec![joining_by_invite(B)]);
        assert!(is_join_news(&joining_by_invite(B)) && is_join_news(&joined(B)) && !is_join_news(&joining(B)));

        // No token: held for a reply, the fallback.
        let (mut held, _) = inviter();
        assert!(held.on_join_request(B, &[], None, &[A], 0, T0), "held");
        assert_eq!((held.join(), held.stats.by_invite), (None, 0), "it waits for a reply");
        assert!(held.take_acts().is_empty());
        // Another invite's id (an earlier session of A's): refused at once, saying why (@design-reviewer's M1).
        let (mut stale, _) = inviter();
        assert!(stale.on_join_request(B, &[5; 8], None, &[A], 0, T0), "answered by the inviter itself");
        let why = stale_invite(A);
        assert_eq!(stale.take_acts(), vec![Act::Refuse(B, refusal(&why))]);
        assert_eq!(stale.take_notices(), vec![couldnt_join(B, &why)]);
        assert_eq!(stale.join(), None);
        // Expired by the time the hello comes: refused saying so (@engine-architect's L1).
        let (mut late, _) = inviter();
        late.invite.expiry_unix_s = crate::net::unix_now() - 1;
        assert!(late.on_join_request(B, &[4; 8], None, &[A], 0, T0));
        assert_eq!(late.take_acts(), vec![Act::Refuse(B, refusal(INVITE_EXPIRED))]);

        // Single use (the coordinator's ruling 11-28): the invite binds to B. While B's join runs, C is told another
        // player has it.
        let c = MemberKey([0x0c; 32]);
        let d = MemberKey([0x0d; 32]);
        assert!(inv.on_join_request(c, &[4; 8], None, &[A], 0, T0), "answered by the inviter itself");
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(INVITE_TAKEN))]);
        // B's join fails before its `Admit` (the coordinator's ruling): the invite is spent and a fresh one replaces it,
        // so the inviter can invite someone else at once and a leaked copy of the old id stays dead, for B too.
        inv.tick(&AgreeAt { members: vec![A], epoch: 0, final_height: 1, final_cut: None }, None, &|| None, T0);
        inv.on_link_up(B);
        inv.on_link_down(B, &[A], T0);
        let _ = inv.take_acts();
        let failed = inv.invite().clone();
        assert_ne!(failed.id, [4; 8]);
        assert_eq!(failed.pin, Some(Pin { epoch: 0, members: pe_agree::core::members_hash(LINE, 0, &[A]).0 }));
        let notices = inv.take_notices();
        assert!(!notices.iter().any(|n| n.contains(&failed.encode())), "no friend code on the console: {notices:?}");
        for k in [c, B] {
            assert!(inv.on_join_request(k, &[4; 8], None, &[A], 0, T0));
            assert_eq!(inv.take_acts(), vec![Act::Refuse(k, refusal(INVITE_USED))], "the failed join's id is dead");
        }
        assert!(inv.on_join_request(c, &failed.id, None, &[A], 0, T0));
        assert_eq!(inv.join(), Some((c, Step::Welcomed, false)), "the fresh one lets C in");
        let _ = (inv.take_acts(), inv.take_notices());
        // C a member is not yet the end of C's join: the invite is still C's.
        slotted(&mut inv, c, Step::Admitted);
        inv.tick(&AgreeAt { members: vec![A, c], epoch: 1, final_height: 3, final_cut: None }, None, &|| None, T0);
        assert_eq!(inv.invite().id, failed.id, "C is a member, still joining");
        // Once C's join ends (imported, then a final cut), the invite is spent and a fresh one replaces it, pinned to
        // the session as it is now.
        inv.join.as_mut().expect("C's join").step = Step::Imported;
        inv.tick(&AgreeAt { members: vec![A, c], epoch: 1, final_height: 4, final_cut: None }, None, &|| None, T0);
        inv.tick(&AgreeAt { members: vec![A, c], epoch: 1, final_height: 5, final_cut: None }, None, &|| None, T0);
        assert_eq!(inv.join(), None, "C is in");
        let fresh = inv.invite().clone();
        assert_ne!(fresh.id, failed.id);
        assert_eq!(fresh.pin, Some(Pin { epoch: 1, members: pe_agree::core::members_hash(LINE, 1, &[A, c]).0 }));
        assert!(!inv.take_notices().iter().any(|n| n.contains(&fresh.encode())), "no friend code on the console");
        inv.join = None;
        let _ = inv.take_acts();
        assert!(inv.on_join_request(d, &failed.id, None, &[A, c], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(d, refusal(INVITE_USED))], "the old text is used");
        assert!(inv.on_join_request(d, &fresh.id, None, &[A, c], 1, T0));
        assert_eq!(inv.join(), Some((d, Step::Welcomed, false)), "the fresh one lets D in at n = 2");
        assert_eq!(inv.take_acts(), vec![Act::Welcome(d)]);
    }

    /// Join by address (M2, `crate::address`): a hello carrying a live ticket of a visible session's card starts the
    /// join at once (C14), and its `Admit` makes B an admin, as every joiner (11-29). It is refused, saying why, from an address
    /// the visibility doesn't take, once MAX_PLAYERS are in (B5), or while Closed; a ticket from no card of this
    /// session's is the old path's (another invite's id).
    #[test]
    fn a_hello_with_a_live_ticket_joins_by_address_as_an_admin() {
        use pe_world::components::Visibility;
        let lan: Option<std::net::SocketAddr> = Some("192.168.1.20:24642".parse().unwrap());
        let seed = [7; 32];
        let me = MemberKey(pe_net_crypto::identity::Identity::from_seed(&seed).public());
        let with_card = |v: Visibility, members: &[MemberKey]| {
            let (inv, _) = inviter();
            let mut inv = Inviter { me, ..inv }.with_address(seed, "A's domain".into());
            let card = inv.address_tick(T0, v, vec![me], members.to_vec(), 0).flatten();
            let ticket = card.map(|c| pe_net_crypto::status::StatusCard::verify(&c).unwrap().ticket);
            (inv, ticket)
        };
        let (mut inv, ticket) = with_card(Visibility::Lan, &[me]);
        let ticket = ticket.expect("a LAN session's card");
        assert!(inv.on_join_request(B, &ticket, lan, &[me], 0, T0));
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "welcomed at once");
        assert_eq!((inv.stats.by_address, inv.stats.by_invite), (1, 0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        assert_eq!(inv.take_notices(), vec![joining_by_address(B)]);
        assert!(is_join_news(&joining_by_address(B)));
        // A joiner by address builds the world's scripts first, as one by invite does (here none).
        inv.offer_scripts(Vec::new(), T0);
        assert_eq!(inv.take_acts(), vec![Act::Send(B, AppMsg::JoinScripts(0))]);
        inv.on_message(B, AppMsg::JoinReady, &[me], T0);
        let entry = inv.take_entry(&[], false, T0).expect("the Admit");
        assert_eq!(
            Admit::decode(&entry),
            Some(Some(Admit::new(B, pe_world::perm::ADMIN | pe_world::perm::EDIT | pe_world::perm::AGENT))),
            "an admin who may edit and act through an agent"
        );
        // From the Internet at LAN and VPN: refused.
        let (mut inv, ticket) = with_card(Visibility::Lan, &[me]);
        let public = Some("203.0.113.9:4000".parse().unwrap());
        assert!(inv.on_join_request(B, &ticket.unwrap(), public, &[me], 0, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(crate::address::LAN_ONLY))]);
        assert_eq!((inv.join(), inv.stats.by_address_refused), (None, 1));
        // No address (a connection that moved since its handshake): refused at LAN, taken at Internet (L1).
        let (mut inv, ticket) = with_card(Visibility::Lan, &[me]);
        assert!(inv.on_join_request(B, &ticket.unwrap(), None, &[me], 0, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(crate::address::LAN_ONLY))]);
        let (mut inv, ticket) = with_card(Visibility::Internet, &[me]);
        assert!(inv.on_join_request(B, &ticket.unwrap(), None, &[me], 0, T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        // The admin closed it since the last card: judged on the visibility read at the request (L2).
        let (mut inv, ticket) = with_card(Visibility::Lan, &[me]);
        inv.note_visibility(Visibility::Closed);
        assert!(inv.on_join_request(B, &ticket.unwrap(), lan, &[me], 0, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(&stale_invite(me)))], "no ticket is taken then");
        // Two players already: a third is welcomed (n >= 3). MAX_PLAYERS already: full (B5).
        let c = MemberKey([0x0c; 32]);
        let (mut inv, ticket) = with_card(Visibility::Internet, &[me, c]);
        assert!(inv.on_join_request(B, &ticket.unwrap(), lan, &[me, c], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        let mut full = vec![me];
        full.extend((1..crate::address::MAX_PLAYERS as u8).map(|i| MemberKey([0x10 + i; 32])));
        let (mut inv, ticket) = with_card(Visibility::Internet, &full);
        assert!(inv.on_join_request(B, &ticket.unwrap(), lan, &full, 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(crate::address::FULL))]);
        // Closed: no card, no ticket taken; a token nobody issued is another invite's id, refused as before.
        let (mut inv, ticket) = with_card(Visibility::Closed, &[me]);
        assert_eq!(ticket, None);
        assert!(inv.on_join_request(B, &[9; 8], lan, &[me], 0, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(&stale_invite(me)))]);
        assert_eq!(inv.stats.by_address, 0);
    }

    /// The inviter, B's reply taken, B welcomed and ready: the `Admit` waits to be written.
    fn ready() -> Inviter {
        let (mut inv, reply) = inviter();
        inv.on_reply(reply.clone(), &[A], 0, T0);
        assert!(inv.on_join_request(B, &[], None, &[A], 0, T0), "B's hello is the join's");
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "not ready before the scripts went");
        assert!(inv.wants_scripts());
        inv.offer_scripts(Vec::new(), T0);
        assert!(!inv.wants_scripts(), "once");
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.join(), Some((B, Step::Ready, false)));
        assert_eq!(
            inv.take_acts(),
            vec![
                Act::TakeReply(reply),
                Act::Welcome(B),
                Act::Send(B, AppMsg::JoinScripts(0)),
                Act::ClockMembers(vec![B])
            ],
            "dial B, welcome it, send it the world's scripts (none), and count its ready clock"
        );
        inv
    }

    /// M2 F6 A: while B's join waits at Ready with its clock counted, the list for pe-net keeps B whatever the members
    /// are, so an epoch switch for another join (two joins at once) doesn't drop it, which pe-net would read as B's
    /// removal and close its link mid-join.
    #[test]
    fn a_ready_joiner_stays_on_the_clock_list_through_another_member_s_admission() {
        let inv = ready();
        let d = MemberKey([0x0d; 32]);
        assert_eq!(inv.clock_members(&[A]), vec![B]);
        let mut both = vec![B, d];
        both.sort();
        assert_eq!(inv.clock_members(&[A, d]), both, "D's admission switched the epoch: B is still on it");
    }

    /// M2 F6 A: a joiner that got in and then left before its join ended here (the final cut after its import not
    /// yet seen) is off pe-net's list at the leave's epoch switch. Kept, as GitHub's n = 3 quit showed, its inviter
    /// never closed its link with code 9 and its quit waited out its bound. `was_member` is set at the first tick
    /// that sees the joiner among the members; a joiner admitted and gone before any such tick would still be put
    /// back, but it has to import and act before its `Leave`, over many ticks, so that isn't reached
    /// (@engine-architect's read of the fix).
    #[test]
    fn a_joiner_that_got_in_and_left_is_off_the_clock_list() {
        let mut inv = ready();
        assert_eq!(inv.clock_members(&[A]), vec![B], "ready, not a member yet");
        inv.join.as_mut().expect("B's join").was_member = true;
        assert_eq!(inv.clock_members(&[A, B]), vec![B], "a member");
        assert_eq!(inv.clock_members(&[A]), Vec::<MemberKey>::new(), "B left: off the list");
    }

    /// M2 F5 piece A (design note 6.1; @coordinator-opus, 2026-12-08: it lands before F4b, which removes a member that
    /// stamps an admin action without a grant). While the grant is unknown the `Admit` waits at Ready. Once the agreed
    /// world says this member holds no admin grant, it lets nobody in: the join whose `Admit` was about to be handed
    /// out fails, saying why, and the `Admit` never is, while a join already at its `Admit` goes on untouched. A hello
    /// with the invite, a join by address and a pasted reply are refused so, and the published invite says why. With
    /// no agreed world the last answer stands; with the grant back, joins go ahead.
    #[test]
    fn a_member_without_an_admin_grant_lets_nobody_in() {
        let slot: InviteNow = Default::default();
        // A member that has just joined, with no agreed world yet, takes its grant from the start it joined from.
        let mut started = ready();
        started.admin = None;
        let mut started = started.with_start_grant(true);
        started.set_admins(None, &[A], T0);
        assert!(started.take_entry(&[], false, T0).is_some(), "the start's grant: the Admit goes");
        let mut no_grant = ready();
        no_grant.admin = None;
        let mut no_grant = no_grant.with_start_grant(false);
        no_grant.set_admins(None, &[A], T0);
        assert_eq!(no_grant.take_entry(&[], false, T0), None, "the start gives no grant: held");
        // While the grant is unknown (no start grant and no agreed world) the Admit waits at Ready.
        let mut unknown = ready();
        unknown.admin = None;
        assert_eq!(unknown.take_entry(&[], false, T0), None, "no Admit on a guess");
        assert_eq!(unknown.join(), Some((B, Step::Ready, false)), "the join waits");
        unknown.set_admins(Some(&[A]), &[A], T0);
        assert!(unknown.take_entry(&[], false, T0).is_some(), "the Admit, once the grant is known");
        // A join at its Admit or past it goes on untouched when the grant goes: its Admit was stamped with it.
        let mut admitted = ready();
        slotted_step(&mut admitted, Step::Admitted);
        let _ = (admitted.take_acts(), admitted.take_notices());
        admitted.set_admins(Some(&[]), &[A], T0);
        assert_eq!(admitted.join(), Some((B, Step::Admitted, false)), "not failed");
        assert!(admitted.take_acts().is_empty() && admitted.take_notices().is_empty(), "nothing said");
        assert_eq!(admitted.stats.failed, 0);

        let mut inv = ready().with_invite_slot(slot.clone());
        let c = MemberKey([0x0c; 32]);
        inv.set_admins(Some(&[A]), &[A], T0);
        assert!(inv.take_acts().is_empty() && inv.take_notices().is_empty(), "an admin: nothing changes");
        inv.set_admins(Some(&[c]), &[A], T0);
        assert_eq!(inv.take_entry(&[], false, T0), None, "no Admit without the grant");
        assert_eq!(inv.join(), None);
        // The refusal before the shorter list, so B hears why rather than a removal (M2 F6 A).
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(NOT_ADMIN)), Act::ClockMembers(vec![])]);
        assert_eq!(inv.take_notices(), vec![couldnt_join(B, NOT_ADMIN)]);
        assert_eq!(slot.lock().unwrap().clone().expect("published").unavailable, Some(NOT_ADMIN));
        // A new hello with the (fresh) invite.
        let id = inv.invite().id;
        assert!(inv.on_join_request(c, &id, None, &[A], 0, T0));
        assert_eq!(inv.join(), None);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(NOT_ADMIN))]);
        assert_eq!(inv.take_notices(), vec![couldnt_join(c, NOT_ADMIN)]);
        // A pasted reply.
        let reply = Reply { invite_id: id, key: c.0, addrs: vec!["127.0.0.1:2".parse().unwrap()] };
        inv.on_reply(reply.clone(), &[A], 0, T0);
        assert!(inv.take_acts().is_empty(), "no dial");
        assert_eq!(inv.take_notices(), vec![format!("That reply code can't be used: {NOT_ADMIN}.")]);
        // No agreed world: still refused.
        inv.set_admins(None, &[A], T0);
        assert!(inv.on_join_request(c, &id, None, &[A], 0, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(NOT_ADMIN))]);
        let _ = inv.take_notices();
        // The grant back: the invite is usable, and the next hello is welcomed.
        inv.set_admins(Some(&[A, c]), &[A], T0);
        assert_eq!(slot.lock().unwrap().clone().expect("published").unavailable, None);
        assert!(inv.on_join_request(c, &id, None, &[A], 0, T0));
        assert_eq!(inv.join(), Some((c, Step::Welcomed, false)));

        // By address: the same refusal, before the card's own checks.
        fn slotted_step(inv: &mut Inviter, step: Step) {
            inv.join.as_mut().expect("in the slot").step = step;
        }
        let (mut inv, ticket, me) = by_address();
        inv.set_admins(Some(&[]), &[me], T0);
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me], 0, T0));
        assert_eq!((inv.join(), inv.stats.by_address), (None, 0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(NOT_ADMIN))]);
    }

    /// The path to the `Admit`: written once, with the joiner's role, and from then A's `Leave` waits for the join.
    #[test]
    fn the_inviter_writes_the_admit_once_b_is_ready_and_holds_its_leave_meanwhile() {
        let mut inv = ready();
        assert!(!inv.holds_leave(), "nothing admitted yet");
        assert!(inv.holds_script_commits(), "B is ready: a script commit now would race the Admit (app.md 4)");
        let entry = inv.take_entry(&[], false, T0).expect("the Admit");
        assert_eq!(Admit::decode(&entry), Some(Some(Admit::new(B, Role::Joiner.perms()))));
        assert_eq!(inv.take_entry(&[], false, T0), None, "taken once");
        inv.entry_written(Ok(()), &[A], T0);
        assert_eq!(inv.join(), Some((B, Step::Admitted, false)));
        assert!(inv.holds_leave(), "a join A admitted is in flight");
        assert_eq!(inv.take_notices(), vec![joining(B)]);
        // B's link closes before E: the join fails, the session is stranded, and the Leave may go.
        inv.on_link_up(B);
        inv.on_link_down(B, &[A], T0);
        assert_eq!(inv.join(), Some((B, Step::Admitted, true)));
        assert!(!inv.holds_leave());
        assert!(inv.holds_script_commits(), "B may still join after all: script commits wait for the join's end");
        assert_eq!(inv.take_notices(), vec![join_failed(B)]);
    }

    /// E's start goes out only once this machine's state is verified at E, so it can serve E to the joiner: before
    /// that pe-diverge answers `NotHeld`, which failed the first two-process demo's join (its one source).
    #[test]
    fn the_start_waits_until_the_inviter_s_state_is_verified_at_e() {
        let mut inv = ready();
        inv.take_entry(&[], false, T0).expect("the Admit");
        inv.entry_written(Ok(()), &[A], T0);
        let _ = (inv.take_acts(), inv.take_notices());
        // A saw epoch 0's members before the switch: the start names them as the ended epoch's.
        inv.tick(&AgreeAt { members: vec![A], epoch: 0, final_height: 2, final_cut: None }, None, &|| None, T0);
        let e = CutRef { line: LINE, height: 3, frame: pe_seams::Frame(18) };
        let at = AgreeAt { members: vec![B, A], epoch: 1, final_height: 3, final_cut: Some(e) };
        let record = start_record(0);
        let start = || Some(record.clone());
        let before = CutRef { height: 2, frame: pe_seams::Frame(12), ..e };
        inv.tick(&at, Some(before), &start, T0);
        inv.tick(&at, None, &start, T0);
        assert_eq!(
            (inv.join(), inv.take_acts()),
            (Some((B, Step::Admitted, false)), vec![]),
            "E isn't verified here yet"
        );
        inv.tick(&at, Some(e), &start, T0);
        assert_eq!(inv.join(), Some((B, Step::Started, false)));
        assert_eq!(
            inv.take_acts(),
            vec![Act::ExpectJoin(B, e), Act::Send(B, AppMsg::JoinStart { start: start_record(0), ended: vec![A] })],
            "E held for B, and the start with epoch 0's members"
        );
        // Script commits wait past E, until a final cut after B's import ends the join (app.md 4).
        assert!(inv.holds_script_commits(), "E is final, the join isn't over");
        let after = |h| AgreeAt { members: vec![B, A], epoch: 1, final_height: h, final_cut: None };
        inv.tick(&after(4), None, &start, T0);
        assert_eq!(inv.join(), Some((B, Step::Started, false)), "at n >= 3 a cut after E needn't be B's");
        inv.on_message(B, AppMsg::JoinImported, &[A, B], T0);
        inv.tick(&after(4), None, &start, T0);
        assert_eq!(inv.join(), Some((B, Step::Imported, false)));
        inv.tick(&after(5), None, &start, T0);
        assert_eq!(inv.join(), None, "a final cut after the import: B is in");
        assert!(!inv.holds_script_commits(), "B is in: script commits go ahead");
    }

    /// A start record of `epoch`, with nothing in it: the inviter reads only its epoch.
    fn start_record(epoch: u64) -> Vec<u8> {
        pe_agree::codec::encode_start(&pe_agree::epoch::EpochStart {
            epoch,
            chain: Vec::new(),
            members: vec![A, B],
            gov: pe_seams::GovState::default(),
            heads: Vec::new(),
            final_high: Vec::new(),
            awaiting: Vec::new(),
            non_voters: Vec::new(),
            checkpoints: Vec::new(),
            total: 0,
            merged: Vec::new(),
            landings: pe_agree::ready::Landings::new(30),
            admitted: Vec::new(),
        })
    }

    fn script(n: u8) -> JoinScript {
        JoinScript {
            v: Hash([n; 32]),
            module: Hash([n + 1; 32]),
            label: format!("{n:02x}000000"),
            archive: vec![n; 9].into(),
        }
    }

    /// B welcomed and sent the world's scripts, with none of its messages yet.
    fn building_join() -> Inviter {
        let (mut inv, reply) = inviter();
        inv.on_reply(reply, &[A], 0, T0);
        assert!(inv.on_join_request(B, &[], None, &[A], 0, T0));
        inv.offer_scripts(vec![script(1), script(3)], T0);
        let acts = inv.take_acts();
        assert_eq!(
            acts[2..],
            [
                Act::Send(B, AppMsg::JoinScript(script(1))),
                Act::Send(B, AppMsg::JoinScript(script(3))),
                Act::Send(B, AppMsg::JoinScripts(2))
            ],
            "each script, then their count"
        );
        let _ = inv.take_notices();
        inv
    }

    /// A world with scripts (the user's build-asymmetry rulings, @coordinator-opus): B is sent every script and
    /// builds them before its `JoinReady`, with no limit while it says it is building; one it can't build refuses it
    /// before any `Admit`, saying who and why to both sides.
    #[test]
    fn a_joiner_builds_the_world_s_scripts_first_with_no_limit_and_one_it_can_t_build_refuses_it() {
        let t_join = i64::try_from(T_JOIN.as_nanos()).unwrap();
        let at = AgreeAt { members: vec![A], epoch: 0, final_height: 1, final_cut: None };
        let tick = |inv: &mut Inviter, ns: i64| inv.tick(&at, None, &|| None, HostTime(T0.0 + ns));
        // Building for three T_join, saying so: the join waits.
        let mut inv = building_join();
        for k in 1..=6 {
            let now = HostTime(T0.0 + k * t_join / 2);
            inv.on_message(B, AppMsg::JoinBuilding { done: 0, total: 2 }, &[A], now);
            tick(&mut inv, k * t_join / 2 + 1);
        }
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)), "still building");
        assert_eq!(inv.take_notices(), vec![building(B, 2)], "said once");
        assert!(!inv.holds_script_commits(), "nothing is held while B builds");
        // Silent for longer than T_join: the join fails, as any step.
        tick(&mut inv, 4 * t_join + 2);
        assert_eq!(inv.join(), None);
        // Can't build: refused before the Admit, B told which script, A's console the same.
        let mut inv = building_join();
        let label = script(3).label;
        inv.on_message(B, AppMsg::JoinCantBuild { label: label.clone(), reason: "Compile".into() }, &[A], T0);
        assert_eq!(inv.join(), None);
        let acts = inv.take_acts();
        assert!(
            acts.iter().any(|a| matches!(a, Act::Refuse(k, r) if *k == B && r.detail.contains(&couldnt_build(&label)))),
            "B is told why: {acts:?}"
        );
        // A's console says why (and prints no friend code since 11-29).
        let notices = inv.take_notices();
        assert_eq!(notices, [couldnt_join(B, &couldnt_build(&label))]);
        assert_eq!(inv.stats.admitted, 0);
    }

    /// A `JoinBuilding` holds the join only for the batch B was sent: none for an empty batch, nor with another count,
    /// nor once done reaches the total; then `T_join` fails the join as any step (@shader-reviewer's M1).
    #[test]
    fn a_joiner_says_building_only_for_the_scripts_it_was_sent() {
        let t_join = i64::try_from(T_JOIN.as_nanos()).unwrap();
        let at = AgreeAt { members: vec![A], epoch: 0, final_height: 1, final_cut: None };
        let tick = |inv: &mut Inviter, ns: i64| inv.tick(&at, None, &|| None, HostTime(T0.0 + ns));
        let claims: [(Vec<JoinScript>, u32, u32); 4] = [
            (Vec::new(), 0, 1),
            (vec![script(1), script(3)], 0, 3),
            (vec![script(1), script(3)], 2, 2),
            (vec![script(1)], 0, 0),
        ];
        for (batch, done, total) in claims {
            let (mut inv, reply) = inviter();
            inv.on_reply(reply, &[A], 0, T0);
            assert!(inv.on_join_request(B, &[], None, &[A], 0, T0));
            inv.offer_scripts(batch.clone(), T0);
            for k in 1..=6 {
                let now = HostTime(T0.0 + k * t_join / 2);
                inv.on_message(B, AppMsg::JoinBuilding { done, total }, &[A], now);
                tick(&mut inv, k * t_join / 2 + 1);
            }
            assert_eq!(inv.join(), None, "{} sent, building {done}/{total}: ignored, so T_join failed it", batch.len());
        }
    }

    /// A's inviter with join by address on, its LAN card out, A alone: the inviter, a live ticket and A's key.
    fn by_address() -> (Inviter, Vec<u8>, MemberKey) {
        let seed = [7; 32];
        let me = MemberKey(pe_net_crypto::identity::Identity::from_seed(&seed).public());
        let (inv, _) = inviter();
        let mut inv = Inviter { me, ..inv }.with_address(seed, "A's domain".into());
        inv.set_admins(Some(&[me]), &[me], T0);
        let card = inv.address_tick(T0, pe_world::components::Visibility::Lan, vec![me], vec![me], 0).flatten();
        let ticket = pe_net_crypto::status::StatusCard::verify(&card.expect("a LAN card")).unwrap().ticket;
        (inv, ticket.to_vec(), me)
    }

    fn lan(n: u8) -> Option<std::net::SocketAddr> {
        Some(std::net::SocketAddr::from(([192, 168, 1, n], 24642)))
    }

    /// The join slot is taken at `JoinReady` (@coordinator-opus's ruling): two joiners build at once, holding no slot;
    /// the first ready takes it, the second is told busy (which keeps its join alive) until the slot is free, then
    /// takes it in turn.
    #[test]
    fn joiners_build_at_once_and_the_first_ready_takes_the_slot() {
        let (mut inv, ticket, me) = by_address();
        let c = MemberKey([0x0c; 32]);
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me], 0, T0));
        assert!(inv.on_join_request(c, &ticket, lan(21), &[me], 0, T0));
        assert_eq!(inv.builders(), vec![B, c], "both welcomed, building");
        inv.offer_scripts(vec![script(1)], T0);
        let acts = inv.take_acts();
        for k in [B, c] {
            assert!(acts.contains(&Act::Send(k, AppMsg::JoinScripts(1))), "{k:?} was sent the scripts");
        }
        inv.on_message(c, AppMsg::JoinReady, &[me], T0);
        assert_eq!(inv.join_of(c), Some((Step::Ready, false)), "C was ready first");
        assert_eq!(inv.take_acts(), vec![Act::ClockMembers(vec![c])]);
        assert!(inv.holds_script_commits());
        let later = HostTime(T0.0 + 20_000_000_000);
        inv.on_message(B, AppMsg::JoinReady, &[me], later);
        assert_eq!(inv.take_acts(), vec![Act::Send(B, AppMsg::JoinBusy)], "B asks again later");
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)), "still building, holding no slot");
        // Busy restarted B's `T_join`: 35 s after its scripts, B is still in; C's link closing frees the slot
        // without touching B.
        let at = AgreeAt { members: vec![me], epoch: 0, final_height: 1, final_cut: None };
        inv.tick(&at, None, &|| None, HostTime(T0.0 + 35_000_000_000));
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)));
        inv.on_link_up(c);
        inv.on_link_down(c, &[me], later);
        assert_eq!(inv.join_of(c), None);
        let _ = inv.take_acts();
        inv.on_message(B, AppMsg::JoinReady, &[me], later);
        assert_eq!(inv.join_of(B), Some((Step::Ready, false)), "B takes the free slot");
        assert_eq!(inv.take_acts(), vec![Act::ClockMembers(vec![B])]);
    }

    /// A builder welcomed beside a joiner that is then admitted was pinned to the session before it: its pin no longer
    /// holds, so it fails before any `Admit`, saying the players changed, and its later ready is no claim on the slot
    /// (@shader-reviewer's M1).
    #[test]
    fn a_builder_whose_pin_another_join_moved_fails_before_its_admit() {
        let (mut inv, ticket, me) = by_address();
        let c = MemberKey([0x0c; 32]);
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me], 0, T0));
        assert!(inv.on_join_request(c, &ticket, lan(21), &[me], 0, T0));
        inv.offer_scripts(vec![script(1)], T0);
        inv.on_message(B, AppMsg::JoinReady, &[me], T0);
        let _ = inv.take_entry(&[script(1)], false, T0).expect("B's Admit");
        inv.entry_written(Ok(()), &[me], T0);
        let _ = (inv.take_acts(), inv.take_notices());
        // Still the session C was welcomed into: C builds on.
        let before = AgreeAt { members: vec![me], epoch: 0, final_height: 1, final_cut: None };
        inv.tick(&before, None, &|| None, T0);
        assert_eq!(inv.join_of(c), Some((Step::Welcomed, false)));
        // B is in: C's pin no longer holds.
        let after = AgreeAt { members: vec![me, B], epoch: 1, final_height: 2, final_cut: None };
        inv.tick(&after, None, &|| None, T0);
        assert_eq!(inv.join_of(c), None, "C failed");
        assert!(inv.take_acts().contains(&Act::Refuse(c, refusal(PLAYERS_CHANGED))), "C is told why");
        assert_eq!(inv.join_of(B), Some((Step::Admitted, false)), "B's join goes on");
        inv.on_message(c, AppMsg::JoinReady, &[me, B], T0);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(NOT_JOINING))], "no claim on the slot");
    }

    /// Ruling (U) (@coordinator-opus, 2026-11-29): a friend building by invite beside a joiner by address whose `Admit`
    /// moves the members is refused [`GOT_IN_FIRST`], and its invite stays live and unbound, so the friend's next hello
    /// with the same id builds again. A failure of the friend's own (here a script it can't build) still spends it.
    #[test]
    fn an_invite_s_friend_beaten_to_the_slot_uses_the_same_invite_again() {
        let (mut inv, ticket, me) = by_address();
        let f = MemberKey([0x0f; 32]);
        let id = inv.invite().id;
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me], 0, T0));
        assert!(inv.on_join_request(f, &id, None, &[me], 0, T0));
        assert_eq!(inv.invite_bound, Some(f));
        inv.offer_scripts(vec![script(1)], T0);
        inv.on_message(B, AppMsg::JoinReady, &[me], T0);
        let _ = inv.take_entry(&[script(1)], false, T0).expect("B's Admit");
        inv.entry_written(Ok(()), &[me], T0);
        let _ = (inv.take_acts(), inv.take_notices());
        let after = AgreeAt { members: vec![me, B], epoch: 1, final_height: 2, final_cut: None };
        inv.tick(&after, None, &|| None, T0);
        assert!(inv.take_acts().contains(&Act::Refuse(f, refusal(GOT_IN_FIRST))), "F is told to use it again");
        assert_eq!((inv.join_of(f), inv.invite().id, inv.invite_bound), (None, id, None), "live and unbound");
        // F again, with the same invite: it builds.
        assert!(inv.on_join_request(f, &id, None, &[me, B], 1, T0));
        assert_eq!((inv.join_of(f), inv.invite_bound), (Some((Step::Welcomed, false)), Some(f)));
        // A failure of F's own spends it.
        inv.offer_scripts(vec![script(1)], T0);
        let label = "lamp".to_string();
        inv.on_message(f, AppMsg::JoinCantBuild { label: label.clone(), reason: "rustc".into() }, &[me, B], T0);
        assert_eq!(inv.join_of(f), None);
        assert_ne!(inv.invite().id, id, "spent and renewed");
        assert_eq!(inv.invite_bound, None);
    }

    /// One builder per source: an IPv4 address, or an IPv6 /64, a v4-mapped address counting as its v4
    /// (@shader-reviewer's L1).
    #[test]
    fn a_source_is_an_ipv4_address_or_an_ipv6_64() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert_eq!(source_of(ip("192.168.1.20")), ip("192.168.1.20"));
        assert_eq!(source_of(ip("2001:db8:1:2:aaaa::1")), source_of(ip("2001:db8:1:2:bbbb::9")), "one /64");
        assert_ne!(source_of(ip("2001:db8:1:2::1")), source_of(ip("2001:db8:1:3::1")), "another /64");
        assert_eq!(source_of(ip("::ffff:192.168.1.20")), ip("192.168.1.20"));
    }

    /// At most [`MAX_ADDRESS_BUILDERS`] joiners by address build at once, one per source address; the next is refused
    /// busy and nobody is evicted. An invite's joiner sits outside the cap.
    #[test]
    fn builders_by_address_are_capped_one_per_address_and_none_is_evicted() {
        let (mut inv, ticket, me) = by_address();
        let keys: Vec<MemberKey> = (0..MAX_ADDRESS_BUILDERS as u8).map(|n| MemberKey([0x40 + n; 32])).collect();
        for (n, k) in keys.iter().enumerate() {
            assert!(inv.on_join_request(*k, &ticket, lan(30 + n as u8), &[me], 0, T0));
        }
        let _ = (inv.take_acts(), inv.take_notices());
        let (late, twin) = (MemberKey([0x50; 32]), MemberKey([0x51; 32]));
        assert!(inv.on_join_request(late, &ticket, lan(60), &[me], 0, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(late, refusal(BUSY))], "past the cap: busy");
        assert_eq!(inv.builders(), keys, "nobody evicted");
        // One builder per address, under the cap too.
        let (mut inv, ticket, me) = by_address();
        assert!(inv.on_join_request(keys[0], &ticket, lan(30), &[me], 0, T0));
        assert!(inv.on_join_request(twin, &ticket, lan(30), &[me], 0, T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(keys[0]), Act::Refuse(twin, refusal(BUSY))]);
        assert_eq!(inv.stats.by_address_refused, 1);
        // The invite's joiner beside a full table of builders by address.
        let (mut inv, ticket, me) = by_address();
        for (n, k) in keys.iter().enumerate() {
            assert!(inv.on_join_request(*k, &ticket, lan(30 + n as u8), &[me], 0, T0));
        }
        let pin = pe_net_crypto::identity::Pin { epoch: 0, members: pe_agree::core::members_hash(LINE, 0, &[me]).0 };
        inv.invite.pin = Some(pin);
        let id = inv.invite.id;
        assert!(inv.on_join_request(B, &id, None, &[me], 0, T0));
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)), "the invite's joiner is welcomed");
        assert_eq!(inv.builders().len(), MAX_ADDRESS_BUILDERS + 1);
    }

    /// A `JoinReady` from a key that isn't building here (never welcomed, or whose join failed) is refused, never a
    /// fresh claim on the slot.
    #[test]
    fn a_join_ready_from_a_key_not_building_here_is_refused() {
        let (mut inv, _) = inviter();
        let d = MemberKey([0x0d; 32]);
        inv.on_message(d, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(d, refusal(NOT_JOINING))]);
        assert_eq!(inv.join(), None);
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinCantBuild { label: script(1).label, reason: "Compile".into() }, &[A], T0);
        let _ = inv.take_acts();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(NOT_JOINING))], "its join failed");
        assert_eq!(inv.join(), None);
        // A member's own JoinReady is nobody's claim: ignored.
        inv.on_message(A, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![]);
    }

    /// A script that came after B's batch (committed by another before B's ready) goes to B, and the `Admit` waits for
    /// B's `JoinReady` again; one this member committed that its world hasn't stepped yet waits too. B stays a clock
    /// member, and from its first ready this member's script commits wait, so the round ends.
    #[test]
    fn a_script_newer_than_the_joiner_s_batch_goes_to_it_before_the_admit() {
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![Act::ClockMembers(vec![B])]);
        assert!(inv.holds_script_commits());
        assert_eq!(inv.take_entry(&[script(1), script(3)], true, T0), None, "a commit of this member's, unstepped");
        assert_eq!(inv.take_entry(&[script(1), script(3), script(5)], false, T0), None, "a new one");
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)));
        assert_eq!(
            inv.take_acts(),
            vec![Act::Send(B, AppMsg::JoinScript(script(5))), Act::Send(B, AppMsg::JoinScripts(1))],
            "only the new one"
        );
        assert!(inv.holds_script_commits(), "still held, B keeping the slot");
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![], "B counts among the clock members already");
        let entry = inv.take_entry(&[script(1), script(3), script(5)], false, T0).expect("the Admit");
        assert_eq!(Admit::decode(&entry), Some(Some(Admit::new(B, Role::Joiner.perms()))));
        // The newer version's build is bounded by T_join: B holds the slot, so a `JoinBuilding` doesn't restart it.
        let t_join = i64::try_from(T_JOIN.as_nanos()).unwrap();
        let at = AgreeAt { members: vec![A], epoch: 0, final_height: 1, final_cut: None };
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        let _ = inv.take_entry(&[script(1), script(3), script(5)], false, T0);
        for k in 1..=3 {
            let now = HostTime(T0.0 + k * t_join / 2);
            inv.on_message(B, AppMsg::JoinBuilding { done: 0, total: 1 }, &[A], now);
            inv.tick(&at, None, &|| None, HostTime(now.0 + 1));
        }
        assert_eq!(inv.join(), None, "T_join failed it");
        // A failure from here sets the clock members back.
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        let _ = inv.take_entry(&[script(1), script(3), script(5)], false, T0);
        let _ = inv.take_acts();
        inv.on_link_up(B);
        inv.on_link_down(B, &[A], T0);
        assert!(inv.take_acts().contains(&Act::ClockMembers(Vec::new())));
        assert_eq!((inv.join(), inv.holds_script_commits()), (None, false));
    }

    /// The held start lifted the interim refusal (@coordinator-opus's ruling 2026-11-29, SCRIPTS_PAST_TWO): a world with
    /// scripts takes a join at any n, by invite or by address. A join whose replica lacks a module waits after its import
    /// instead (sim.rs's held start).
    #[test]
    fn a_world_with_scripts_takes_a_join_with_two_players_in() {
        let c = MemberKey([0x0c; 32]);
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], 1, T0));
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)));
        let (mut inv, ticket, me) = by_address();
        assert!(inv.on_join_request(B, &ticket, lan(20), &[me, c], 1, T0));
        assert_eq!(inv.join_of(B), Some((Step::Welcomed, false)));
    }

    /// A hitch longer than `T_welcome` (@logic-eng's measurement): pe-net closes B's unread dial, B dials again, and
    /// that close is read after B's welcome. It isn't B's link: the join goes on, and B's redial is welcomed again,
    /// not refused as a used invite. A link that came up and then closed still fails the join.
    #[test]
    fn a_dial_closed_before_it_came_up_leaves_a_welcomed_join_and_its_redial_is_welcomed() {
        let c = MemberKey([0x0c; 32]);
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)]);
        let _ = inv.take_notices();
        inv.on_link_down(B, &[A, c], T0);
        assert_eq!(
            (inv.take_acts(), inv.join_of(B)),
            (vec![], Some((Step::Welcomed, false))),
            "the unread dial's close"
        );
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(B)], "the redial, welcomed again");
        assert_eq!(inv.invite_bound, Some(B), "the invite still B's");
        inv.on_link_up(B);
        inv.on_link_down(B, &[A, c], T0);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal("their connection closed"))], "its link closed");
        assert_eq!(inv.join_of(B), None);
    }

    /// The join slot on J and session-full: a builder by invite holds the invite as J's join did, and its failure
    /// before its `Admit` (here its link closing) renews the invite. An `Admit` waiting for its key's departure holds the join at most DEPARTURE_WAIT x `T_join`;
    /// past it, `T_join` fails the join and the invite is renewed (@engine-architect's Low on J).
    #[test]
    fn a_builder_by_invite_holds_the_invite_and_a_departure_that_never_comes_ends_its_join() {
        let c = MemberKey([0x0c; 32]);
        let at = AgreeAt { members: vec![A, c], epoch: 1, final_height: 1, final_cut: None };
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], 1, T0));
        assert_eq!(
            (inv.join_of(B), inv.invite_bound, inv.join.is_none()),
            (Some((Step::Welcomed, false)), Some(B), true)
        );
        let _ = (inv.take_acts(), inv.take_notices());
        inv.on_link_up(B);
        inv.on_link_down(B, &[A, c], T0);
        assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal("their connection closed"))]);
        assert_eq!(inv.join_of(B), None);
        assert_ne!(inv.invite().id, [4; 8], "renewed");
        assert_eq!(inv.invite_bound, None);
        // The departure wait, capped.
        let (mut inv, _) = inviter();
        let t_join: i64 = 1_000;
        inv.t_join_handle().store(t_join as u64, Ordering::Relaxed);
        let first = inv.invite().id;
        assert!(inv.on_join_request(B, &first, None, &[A, c], 1, T0));
        slotted(&mut inv, B, Step::Ready);
        inv.entry = Some(vec![1]);
        let _ = (inv.take_acts(), inv.take_notices());
        let wait = t_join * DEPARTURE_WAIT as i64;
        for k in 0..=4 {
            let now = HostTime(T0.0 + k * wait / 4);
            assert!(inv.awaits_departure(&[B], now), "the Admit waits");
            inv.tick(&at, None, &|| None, now);
            assert_eq!(inv.join(), Some((B, Step::Ready, false)), "held within the cap ({k})");
        }
        let past = HostTime(T0.0 + wait + t_join / 2);
        assert!(inv.awaits_departure(&[B], past), "still waits, but its clock runs");
        inv.tick(&at, None, &|| None, past);
        assert_eq!(inv.join(), Some((B, Step::Ready, false)), "not yet T_join since the last reset");
        let late = HostTime(T0.0 + wait + 2 * t_join);
        assert!(inv.awaits_departure(&[B], late));
        inv.tick(&at, None, &|| None, late);
        assert_eq!(inv.join(), None, "T_join failed it");
        let acts = inv.take_acts();
        assert!(
            acts.iter().any(|a| matches!(a, Act::Refuse(k, r) if *k == B && r.detail.contains("departure"))),
            "{acts:?}"
        );
        assert_ne!(inv.invite().id, first, "renewed");
    }

    /// P2-6' (v0.1.3's join guard, the user's U3 (b)): B's `Admit` waits while agreement awaits a member at the frame
    /// it was first ready at (pinned there), with no limit on the join's clock. For `WAIT_TOLD_AFTER` nobody is told
    /// (a live member is awaited that long at most, @fable-reviewer's M1); then the console says whom it waits for,
    /// again only when a member joins the list (@engine-architect's L1), and B hears the list every `T_join` / 3. A long
    /// wait that clears is taken again from the present frame, which catches D, silent after the pin (fable's L1);
    /// once nobody is awaited there, or only this machine and B are named, the `Admit` goes.
    #[test]
    fn an_admit_waits_quietly_then_says_whom_for_and_goes_once_nobody_is_awaited() {
        use std::cell::{Cell, RefCell};
        let (c, d) = (MemberKey([0x0c; 32]), MemberKey([0x0d; 32]));
        let at = AgreeAt { members: vec![A, c, d], epoch: 1, final_height: 1, final_cut: None };
        let (mut inv, _) = inviter();
        let t_join = T_JOIN.as_nanos() as i64;
        let id = inv.invite().id;
        assert!(inv.on_join_request(B, &id, None, &[A, c, d], 1, T0));
        slotted(&mut inv, B, Step::Ready);
        inv.entry = Some(vec![1]);
        let _ = (inv.take_acts(), inv.take_notices());
        let secs = |s: f64| HostTime(T0.0 + (s * 1e9) as i64);
        let asked = RefCell::new(Vec::new());
        let silent = RefCell::new(vec![c]);
        let late_d = Cell::new(false);
        let awaited = |f: Frame| {
            asked.borrow_mut().push(f);
            if late_d.get() && f >= Frame(200) { vec![d] } else { silent.borrow().clone() }
        };
        // Quiet for WAIT_TOLD_AFTER.
        for t in [0.0, 2.0, 4.9] {
            assert!(inv.awaits_members(Frame(100 + t as u64), awaited, secs(t)), "held at {t} s");
        }
        assert_eq!((inv.take_notices(), inv.take_acts()), (vec![], vec![]), "nobody told within the grace");
        // Then told, and held for five T_join without its clock failing it.
        let mut sent = 0;
        for k in 0..=150 {
            let t = 5.0 + k as f64;
            assert!(inv.awaits_members(Frame(300), awaited, secs(t)), "held at {t} s");
            inv.tick(&at, None, &|| None, secs(t));
            assert_eq!(inv.join(), Some((B, Step::Ready, false)), "held at {t} s");
            sent += inv.take_acts().iter().filter(|a| **a == Act::Send(B, AppMsg::JoinWaiting(vec![c]))).count();
        }
        assert!(asked.borrow().iter().all(|f| *f == Frame(100)), "always counted at the pinned frame");
        assert_eq!(inv.take_notices(), vec![waiting_for(B, &[c])], "said once");
        let every = t_join / 3;
        assert_eq!(sent as i64, 150_000_000_000 / every + 1, "B hears it every T_join / 3");
        // D joins the list: said again; D leaves it: not.
        *silent.borrow_mut() = vec![c, d];
        assert!(inv.awaits_members(Frame(300), awaited, secs(156.0)));
        *silent.borrow_mut() = vec![c];
        assert!(inv.awaits_members(Frame(300), awaited, secs(157.0)));
        assert_eq!(inv.take_notices(), vec![waiting_for(B, &[c, d])], "said again only when D was added");
        let acts = inv.take_acts();
        assert_eq!(acts, vec![Act::Send(B, AppMsg::JoinWaiting(vec![c, d]))], "B told of D at once");
        // C is heard; D went silent after the pin. The long wait is taken again from the present frame: held for D.
        silent.borrow_mut().clear();
        late_d.set(true);
        assert!(inv.awaits_members(Frame(250), awaited, secs(158.0)), "held for D at the present frame");
        assert_eq!(asked.borrow().last(), Some(&Frame(250)), "pinned again at the present");
        // D heard: the Admit goes (this machine and B never count).
        late_d.set(false);
        *silent.borrow_mut() = vec![A, B];
        assert!(!inv.awaits_members(Frame(260), awaited, secs(159.0)), "only A and B named");
        assert_eq!(inv.take_entry(&[], false, secs(159.0)), Some(vec![1]), "the Admit goes");
    }

    /// P2-6' (@fable-reviewer's nit on a43667c26): with `T_join` at 9 s the silent grace is `T_join` / 3 (3 s), not
    /// `WAIT_TOLD_AFTER`, so the joiner is told before its own wait runs out.
    #[test]
    fn a_short_t_join_shortens_the_silent_grace_to_a_third_of_it() {
        let c = MemberKey([0x0c; 32]);
        let (mut inv, _) = inviter();
        inv.t_join_handle().store(9_000_000_000, std::sync::atomic::Ordering::Relaxed);
        let id = inv.invite().id;
        assert!(inv.on_join_request(B, &id, None, &[A, c], 1, T0));
        slotted(&mut inv, B, Step::Ready);
        inv.entry = Some(vec![1]);
        let _ = (inv.take_acts(), inv.take_notices());
        let secs = |s: f64| HostTime(T0.0 + (s * 1e9) as i64);
        assert!(inv.awaits_members(Frame(100), |_| vec![c], secs(0.0)));
        assert!(inv.awaits_members(Frame(100), |_| vec![c], secs(2.9)));
        assert_eq!((inv.take_notices(), inv.take_acts()), (vec![], vec![]), "quiet before 3 s");
        assert!(inv.awaits_members(Frame(100), |_| vec![c], secs(3.0)));
        assert_eq!(inv.take_notices(), vec![waiting_for(B, &[c])], "said at 3 s");
        assert_eq!(inv.take_acts(), vec![Act::Send(B, AppMsg::JoinWaiting(vec![c]))], "B told at 3 s");
    }

    /// Only B's reply to this invite starts a join, one at a time, and nobody else's hello is taken meanwhile.
    #[test]
    fn a_reply_to_another_invite_a_member_s_or_a_second_join_is_refused() {
        let (mut inv, reply) = inviter();
        inv.on_reply(Reply { invite_id: [5; 8], ..reply.clone() }, &[A], 0, T0);
        inv.on_reply(Reply { key: A.0, ..reply.clone() }, &[A], 0, T0);
        assert_eq!(inv.join(), None, "another invite's, and this machine's own");
        assert_eq!(inv.stats.replies_refused, 2);
        // The session's epoch moved since the invite (n >= 3): it is still taken.
        inv.on_reply(reply.clone(), &[A, MemberKey([0xdd; 32])], 1, T0);
        assert_eq!(inv.join(), Some((B, Step::Dialing, false)));
        let c = MemberKey([0xcc; 32]);
        inv.on_reply(Reply { key: c.0, ..reply }, &[A], 0, T0);
        assert_eq!(inv.join(), Some((B, Step::Dialing, false)), "a second join waits");
        assert!(!inv.on_join_request(c, &[], None, &[A], 0, T0), "C's hello is refused while B joins");
        assert_eq!(inv.stats.replies_refused, 3);
    }

    /// @ticket:primordial-engine/friend-test-rejoining-after-a-drop-is-refused-wi: B joined, its link dropped, and it
    /// came back by the same invite (or another of A's). It is still a member, so it is told it can't be taken back and
    /// to ask for a new invite; a third player with the invite is let in (n >= 3).
    #[test]
    fn a_member_back_after_a_drop_is_told_to_ask_for_a_new_invite() {
        for token in [[4u8; 8], [5u8; 8]] {
            let (mut inv, _) = inviter();
            assert!(inv.on_join_request(B, &token, None, &[A, B], 1, T0), "the inviter answers it itself");
            assert_eq!(inv.take_acts(), vec![Act::Refuse(B, refusal(BACK_AFTER_DROP))], "token {token:?}");
            assert_eq!(inv.take_notices(), vec![couldnt_join(B, BACK_AFTER_DROP)]);
            assert_eq!(inv.join(), None);
        }
        let (mut inv, _) = inviter();
        let c = MemberKey([0xcc; 32]);
        assert!(inv.on_join_request(c, &[4; 8], None, &[A, B], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Welcome(c)], "a third player");
    }

    /// An invite from before the players changed (n >= 3; the coordinator's ruling 11-28): a third player's early
    /// hello is held for its reply, as at n = 1, and the reply starts its join, welcomed with the session as it is now.
    #[test]
    fn an_invite_from_before_the_players_changed_still_lets_a_player_in() {
        let (mut inv, reply) = inviter();
        let c = MemberKey([0xcc; 32]);
        assert!(inv.on_join_request(c, &[], None, &[A, B], 1, T0));
        assert_eq!((inv.take_acts(), inv.take_notices()), (vec![], vec![]), "held, undecided");
        inv.on_reply(Reply { key: c.0, ..reply }, &[A, B], 1, T0);
        assert_eq!(
            inv.join(),
            Some((c, Step::Welcomed, false)),
            "its reply starts the join, and its held hello is taken"
        );
        assert_eq!(inv.stats.replies_refused, 0);
    }
}
