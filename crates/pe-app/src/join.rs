//! Joining from a cut (app.md 4, "Joining from a cut"): A opens the world alone ([`crate::net::Endpoint::open_alone`])
//! and plays. B joins later at a reconfiguring cut E, the cut that makes A's `Admit` of B effective. At n = 2 nothing
//! becomes final in the new epoch until B votes, so A writes the `Admit` only once B has shown it can start.
//!
//! - **pe-app's messages** ([`AppMsg`]) ride the Protocol lane under [`TAG`]:
//!   - `JoinScript` and `JoinScripts`, A to B, once B is welcomed: every script version the world holds (active, or a
//!     pending commit not voided), each with its source archive and its agreed module, then their count;
//!   - `JoinBuilding`, B to A, while B builds them, and `JoinCantBuild`, B to A, if one doesn't build here;
//!   - `JoinReady`, B to A, once B's checks on the welcome passed, its clock is ready and it built every script;
//!   - `JoinStart`, A to B: pe-agree's start record, once E is final at A;
//!   - `JoinImported`, B to A, once B holds E's state.
//!
//!   pe-agree's wire messages start with a one-byte tag from 1 up, far below the tag's first byte, so neither can be
//!   read as the other. The simulation thread offers each Protocol message to the hook first
//!   ([`crate::sim::NetHook::claim`]), so agreement never sees pe-app's.
//! - **The inviter** ([`Inviter`]) runs one join at a time, on the simulation thread through
//!   [`crate::net::MemberHook`]. Its steps ([`Step`]):
//!   1. the reply a person pastes;
//!   2. B's hello and the welcome, then the world's scripts;
//!   3. `JoinReady`, once B built them (no limit while B says it is building);
//!   4. the `Admit`, written by the simulation thread;
//!   5. E final here, then `JoinStart`;
//!   6. B's import, then the new epoch's first final cut.
//!
//!   Each step starts `T_join` ([`T_JOIN`]) again, and so does each `JoinBuilding`: a slow build takes however long
//!   it takes (the user's ruling), and A plays on meanwhile. The join fails when a step takes longer, or at once when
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
use pe_seams::{Admit, Agreement, Hash, HostTime, LineId, MemberKey, SubmitError};

use crate::genesis::Role;
use crate::leave::{capitalized, player};
use crate::world::DEV_MEMBER;

/// How long a join may take one step (app.md 4): its steps are the `Admit`, `JoinStart` sent, `JoinImported` and the
/// new epoch's first final cut, so the fetch and the catch-up each get a whole `T_join`.
pub const T_JOIN: Duration = Duration::from_secs(30);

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
/// joiner's check of the welcome could pass (app.md 4's M1 limits). After B's join that refuses every third player.
pub const PLAYERS_CHANGED: &str = "the players changed since the invite was made";

/// Why a world with scripts refuses a joiner once two players are in (@coordinator-opus's ruling 2026-11-29): another
/// member's script commit between the joiner's `Admit` and E could activate before the joiner has built it, so the
/// joiner would step without it. The joiner's held start lifts this
/// (@ticket:primordial-engine/scripted-worlds-the-joiner-s-held-start-so-joins).
pub const SCRIPTS_PAST_TWO: &str = "this world has scripts; joining it with more than two players comes later";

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
    /// A join runs that the invite isn't bound to (a join by address): a hello with it is told
    /// [`crate::address::JOINING`] until that join ends, then taken.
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
pub const BACK_AFTER_DROP: &str =
    "this session can't take you back after a drop: ask them for a new invite (their New session)";

/// The tag pe-app's own Protocol-lane messages start with (module doc).
pub const TAG: &[u8] = b"pe.app/";

const K_READY: u8 = 1;
const K_START: u8 = 2;
const K_IMPORTED: u8 = 3;
const K_SCRIPT: u8 = 4;
const K_SCRIPTS: u8 = 5;
const K_BUILDING: u8 = 6;
const K_CANT_BUILD: u8 = 7;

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
}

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
            Some((&K_SCRIPT, rest)) => decode_script(rest),
            Some((&K_SCRIPTS, n)) => Some(AppMsg::JoinScripts(u32::from_le_bytes(n.try_into().ok()?))),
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

/// The one join in flight.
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
    join: Option<Join>,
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
    /// The world holds a script, as the hook last read it ([`Inviter::note_scripts`]).
    scripts: bool,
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
            scripts: false,
        }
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
        let unavailable = if members.len() >= crate::address::MAX_PLAYERS {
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

    /// Whether the world holds a script, as the hook just read it: a join into one is taken only while one player is in
    /// ([`SCRIPTS_PAST_TWO`]).
    pub fn note_scripts(&mut self, holds: bool) {
        self.scripts = holds;
    }

    /// [`SCRIPTS_PAST_TWO`] while the world holds a script and two players are in already.
    fn scripts_refusal(&self, members: &[MemberKey]) -> Option<&'static str> {
        (self.scripts && members.len() >= 2).then_some(SCRIPTS_PAST_TWO)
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
        let joining = self.join.is_some();
        let a = self.address.as_mut()?;
        a.tick(now, crate::net::unix_now(), crate::address::Facts { visibility, members, admins, epoch, joining })
    }

    /// Whether the address side's once-a-second tick is due.
    pub(crate) fn address_due(&self, now: HostTime) -> bool {
        self.address.as_ref().is_some_and(|a| a.due(now))
    }

    /// The join in flight: its key, its step, and whether it failed after its `Admit`.
    pub fn join(&self) -> Option<(MemberKey, Step, bool)> {
        self.join.as_ref().map(|j| (j.key, j.step, j.failed))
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
    /// instead, and the join waits for its `JoinReady` again; so does one this member committed that the world hasn't
    /// stepped yet (`unstepped`), until it has. From the joiner's first `JoinReady` this member's own script commits
    /// wait ([`Inviter::holds_script_commits`]), so this ends.
    pub fn take_entry(&mut self, scripts: &[JoinScript], unstepped: bool, now: HostTime) -> Option<Vec<u8>> {
        let j = self.join.as_mut()?;
        self.entry.as_ref()?;
        if unstepped {
            j.since = now;
            return None;
        }
        let sent = j.sent.get_or_insert_with(BTreeSet::new);
        let new: Vec<JoinScript> = scripts.iter().filter(|s| !sent.contains(&s.v)).cloned().collect();
        if !new.is_empty() {
            self.entry = None;
            j.step = Step::Welcomed;
            j.since = now;
            self.send_scripts(new);
            return None;
        }
        self.entry.take()
    }

    /// Whether the joiner waits for the world's scripts ([`Inviter::offer_scripts`]): it is welcomed and none were
    /// sent yet. Only then is the world's list worth reading.
    pub fn wants_scripts(&self) -> bool {
        self.join.as_ref().is_some_and(|j| j.step == Step::Welcomed && j.sent.is_none() && !j.failed)
    }

    /// The world's scripts, for the joiner to build before its `JoinReady` (app.md 4): each as a `JoinScript`, then
    /// their count. Only once per join, while [`Inviter::wants_scripts`]; a later version goes from
    /// [`Inviter::take_entry`].
    pub fn offer_scripts(&mut self, scripts: Vec<JoinScript>, now: HostTime) {
        if !self.wants_scripts() {
            return;
        }
        if let Some(j) = &mut self.join {
            j.since = now;
        }
        self.send_scripts(scripts);
    }

    fn send_scripts(&mut self, scripts: Vec<JoinScript>) {
        let Some(j) = &mut self.join else { return };
        let sent = j.sent.get_or_insert_with(BTreeSet::new);
        let n = u32::try_from(scripts.len()).unwrap_or(u32::MAX);
        j.batch = n;
        for s in scripts {
            sent.insert(s.v);
            self.acts.push(Act::Send(j.key, AppMsg::JoinScript(s)));
        }
        self.acts.push(Act::Send(j.key, AppMsg::JoinScripts(n)));
    }

    /// Whether the `Admit` waiting must wait longer: its key is one agreement removed for silence whose departure the
    /// world hasn't followed yet (S3 v1.14 `awaiting_departure`), so agreement would void it (coordinator). It stays queued, the join's clock doesn't fail it for the wait (about a round trip), and the
    /// console says the player is rejoining, once.
    pub fn awaits_departure(&mut self, awaiting: &[MemberKey], now: HostTime) -> bool {
        let Some(j) = &mut self.join else { return false };
        if self.entry.is_none() || !awaiting.contains(&j.key) {
            return false;
        }
        j.since = now;
        if self.awaiting_told != Some(j.key) {
            self.awaiting_told = Some(j.key);
            self.notices.push(rejoining(j.key));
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

    /// The join in flight's pin still holds (its own: an invite's, or a join by address's).
    fn join_pin_holds(&self, members: &[MemberKey], epoch: u64) -> bool {
        self.join.as_ref().is_some_and(|j| self.holds(j.pin, members, epoch))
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
        } else if let Some(j) = &self.join {
            Some(format!("{} is joining; paste the next reply code once that join ends.", capitalized(player(j.key))))
        } else {
            (self.invite_refusal(key).or(self.scripts_refusal(members)))
                .map(|why| format!("That reply code can't be used: {why}."))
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
        self.join = Some(Join::new(key, Role::Joiner.perms(), pin, now));
        // The joiner dialled when it printed its reply code, so its hello may be here already.
        if self.held.remove(&key).is_some() {
            self.welcome(key, now);
        }
    }

    /// Welcome the joiner, on every connection its hello comes on: one may be its early dial, already closed, and
    /// the next the inviter's own (pe-net keeps one of them).
    fn welcome(&mut self, key: MemberKey, now: HostTime) {
        if let Some(j) = &mut self.join
            && j.key == key
        {
            if j.step == Step::Dialing {
                j.step = Step::Welcomed;
                j.since = now;
                self.stats.welcomed += 1;
            }
            self.acts.push(Act::Welcome(key));
        }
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
        if self.join.is_none()
            && peer != DEV_MEMBER
            && peer != self.me
            && !members.contains(&peer)
            && self.address.as_ref().is_some_and(|a| a.takes(token, crate::net::unix_now()))
        {
            return self.on_address_join(peer, from, members, epoch, now);
        }
        match &self.join {
            Some(j) if j.key == peer && !j.failed => {
                if j.step <= Step::Welcomed && !self.join_pin_holds(members, epoch) {
                    self.fail(PLAYERS_CHANGED, members, now);
                } else {
                    self.welcome(peer, now);
                }
                true
            }
            // Another key with the invite another player's join holds: it is told so (single use), rather than
            // "not admitted". With the current invite during a join it isn't bound to (by address), it is told to try
            // again in a moment: one join at a time. Any other hello waits for the join to end, and so does the
            // invite's own holder after its join failed (@engine-architect).
            Some(_) if token == self.invite.id && peer != DEV_MEMBER && self.invite_bound != Some(peer) => {
                let full = (members.len() >= crate::address::MAX_PLAYERS).then_some(crate::address::FULL);
                let why = self.invite_refusal(peer).or(full).unwrap_or(crate::address::JOINING);
                self.acts.push(Act::Refuse(peer, refusal(why)));
                self.notices.push(couldnt_join(peer, why));
                true
            }
            Some(_) => false,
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
            None if !self.expired() && peer != DEV_MEMBER => {
                if token != self.invite.id {
                    self.held.insert(peer, now);
                } else if let Some(why) = self
                    .invite_refusal(peer)
                    .or(
                        // MAX_PLAYERS already (B5): as by address.
                        (members.len() >= crate::address::MAX_PLAYERS).then_some(crate::address::FULL),
                    )
                    .or(self.scripts_refusal(members))
                {
                    self.acts.push(Act::Refuse(peer, refusal(why)));
                    self.notices.push(couldnt_join(peer, why));
                } else {
                    // The invite binds to this key until its `Admit` is final; the welcome names the session as it is
                    // now, whatever epoch the invite was made in (the coordinator's ruling 11-28).
                    self.stats.by_invite += 1;
                    self.notices.push(joining_by_invite(peer));
                    self.invite_bound = Some(peer);
                    let pin = Some(self.pin_now(members, epoch));
                    self.join = Some(Join::new(peer, Role::Joiner.perms(), pin, now));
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
        } else {
            self.scripts_refusal(members)
        };
        if let Some(why) = why {
            self.stats.by_address_refused += 1;
            self.acts.push(Act::Refuse(peer, refusal(why)));
            self.notices.push(couldnt_join(peer, why));
            return true;
        }
        self.stats.by_address += 1;
        self.notices.push(joining_by_address(peer));
        self.join = Some(Join::new(peer, Role::Joiner.perms(), Some(pin), now));
        self.welcome(peer, now);
        true
    }

    /// One of pe-app's messages from `from`.
    pub fn on_message(&mut self, from: MemberKey, msg: AppMsg, members: &[MemberKey], now: HostTime) {
        let me = self.me;
        let Some(j) = &mut self.join else { return };
        if j.key != from {
            return;
        }
        // A join that failed after its `Admit` may still come in: its import is what "joined after all" waits for.
        if j.failed {
            if msg == AppMsg::JoinImported && j.step >= Step::Admitted {
                j.step = Step::Imported;
            }
            return;
        }
        match (msg, j.step) {
            // Ready only after the scripts went: the joiner built what it was sent.
            (AppMsg::JoinReady, Step::Welcomed) if j.sent.is_some() => {
                j.step = Step::Ready;
                j.since = now;
                self.entry = Some(Admit::new(from, j.perms).encode().to_vec());
                // The joiner's clock is ready, and the members it converged on are running: only now does it count
                // among this machine's clock members (transport.md 5.4, @design-reviewer's Low 3).
                if !j.clocked {
                    j.clocked = true;
                    let mut clock: Vec<MemberKey> = members.iter().copied().filter(|m| *m != me).collect();
                    clock.push(from);
                    clock.sort();
                    self.acts.push(Act::ClockMembers(clock));
                }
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
                self.fail(&couldnt_build(&label), members, now);
            }
            (AppMsg::JoinImported, Step::Started) => {
                j.step = Step::Imported;
                j.since = now;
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

    /// The joiner's link went down: a join past its welcome fails at once.
    pub fn on_link_down(&mut self, peer: MemberKey, members: &[MemberKey], now: HostTime) {
        if self.join.as_ref().is_some_and(|j| j.key == peer && j.step >= Step::Welcomed) {
            self.fail("their connection closed", members, now);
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
        // A script committed since the join started, two players in: refused before its `Admit` is handed over, where it
        // costs nothing (as at the hello).
        if let Some(why) = self.scripts_refusal(members)
            && self.join.as_ref().is_some_and(|j| !j.failed && (j.step < Step::Ready || self.entry.is_some()))
        {
            self.fail(why, members, now);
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
            let why = format!("the join took no step for {} s", Duration::from_nanos(ns).as_secs());
            self.fail(&why, members, now);
        }
    }

    /// The join failed (module doc). Before its `Admit`: the joiner's link closes, the clock's members are set back,
    /// and another reply may come. After it: the session can't confirm changes until the new epoch's first cut is
    /// final, which ends the join after all.
    fn fail(&mut self, why: &str, members: &[MemberKey], _now: HostTime) {
        let me = self.me;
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
        let key = j.key;
        self.entry = None;
        if j.clocked {
            self.acts.push(Act::ClockMembers(members.iter().copied().filter(|m| *m != me).collect()));
        }
        self.acts.push(Act::Refuse(key, refusal(why)));
        self.notices.push(couldnt_join(key, why));
        self.join = None;
        // The invite was bound to this key, whose join won't reach its `Admit`: it is spent, so a leaked copy stays
        // dead, and a fresh one lets the next player in (the coordinator's ruling on @engine-architect's
        // M1). The session as this machine last ticked it: a join that failed before its `Admit` changed nothing.
        if self.invite_bound == Some(key) {
            let epoch = self.epochs.last_key_value().map_or(self.invite.pin.map_or(0, |p| p.epoch), |(e, _)| *e);
            self.rotate(members, epoch, "the last one's join failed");
        }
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
        ] {
            let bytes = m.encode();
            assert_eq!(AppMsg::decode(&bytes), Some(Some(m.clone())));
            // pe-agree's wire tags are single bytes from 1: the tag's first byte is none of them.
            assert!(pe_agree::codec::decode(&bytes).is_err(), "pe-agree reads {m:?}");
        }
        assert_eq!(AppMsg::decode(b"pe.app/\x09"), Some(None), "the tag, then no message this build knows");
        assert_eq!(AppMsg::decode(b"pe.app/\x02\x05\x00"), Some(None), "a start naming more keys than it carries");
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
        (Inviter::new(A, LINE, invite, replies, T_JOIN), reply)
    }

    /// The published invite says when no friend can use it (the 'session full' follow-up). While B's join holds it, it
    /// is in use, through the end of B's join: B a member, then imported, then a final cut. Only then is it spent and a
    /// fresh one made, so no friend can be refused with a fresh invite while B's join still runs. At MAX_PLAYERS it is
    /// "full", and a hello or a reply with it is refused so, as by address (B5). While a join it isn't bound to runs
    /// (by address), it is busy, and a hello with it is told to try again in a moment.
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
        assert!(inv.on_join_request(B, &first, None, &[A], 0, T0));
        inv.tick(&at(vec![A], 1), None, &none, T0);
        assert_eq!(now().unavailable, Some(INVITE_IN_USE));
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
        // A join the invite isn't bound to (as by address): busy, and a hello with it is told to try again.
        inv.invite_bound = None;
        inv.tick(&at(vec![A, B], 3), None, &none, T0);
        assert_eq!((now().unavailable, now().busy), (None, true));
        let c = MemberKey([0x0c; 32]);
        let _ = (inv.take_acts(), inv.take_notices());
        assert!(inv.on_join_request(c, &now().invite.id, None, &[A, B], 1, T0));
        assert_eq!(inv.take_acts(), vec![Act::Refuse(c, refusal(crate::address::JOINING))]);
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
        inv.join.as_mut().expect("B's join").step = Step::Admitted;
        // Not yet a member (the Admit in flight): the join goes on.
        inv.tick(&at(vec![A, c], 1), None, &none, T0);
        assert_eq!(inv.join(), Some((B, Step::Admitted, false)));
        // A member, then its link closes: failed after its Admit, so the join waits for the epoch's cut.
        inv.tick(&at(vec![A, B, c], 2), None, &none, T0);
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
        assert!(inv.holds_script_commits(), "still held");
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        assert_eq!(inv.take_acts(), vec![], "B counts among the clock members already");
        let entry = inv.take_entry(&[script(1), script(3), script(5)], false, T0).expect("the Admit");
        assert_eq!(Admit::decode(&entry), Some(Some(Admit::new(B, Role::Joiner.perms()))));
        // A failure from here sets the clock members back.
        let mut inv = building_join();
        inv.on_message(B, AppMsg::JoinReady, &[A], T0);
        let _ = inv.take_entry(&[script(1), script(3), script(5)], false, T0);
        let _ = inv.take_acts();
        inv.on_link_down(B, &[A], T0);
        assert!(inv.take_acts().contains(&Act::ClockMembers(Vec::new())));
        assert_eq!((inv.join(), inv.holds_script_commits()), (None, false));
    }

    /// A world with scripts takes a join only while one player is in (@coordinator-opus's ruling 2026-11-29): with two
    /// or more, a joiner by invite, by reply or by address is refused [`SCRIPTS_PAST_TWO`], and so is one whose world
    /// gained a script after its join started, before its `Admit`. A world without scripts takes it at any n.
    #[test]
    fn a_world_with_scripts_takes_a_join_only_at_one_player() {
        use pe_world::components::Visibility;
        let c = MemberKey([0x0c; 32]);
        let refused = |inv: &mut Inviter, k: MemberKey| {
            assert_eq!(inv.take_acts(), vec![Act::Refuse(k, refusal(SCRIPTS_PAST_TWO))]);
            assert_eq!(inv.take_notices(), vec![couldnt_join(k, SCRIPTS_PAST_TWO)]);
            assert_eq!(inv.join(), None);
        };
        // One player in: taken.
        let (mut inv, _) = inviter();
        inv.note_scripts(true);
        assert!(inv.on_join_request(B, &[4; 8], None, &[A], 0, T0));
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)));
        // Two in, by invite: refused, and the invite stays unbound for the next player.
        let (mut inv, reply) = inviter();
        inv.note_scripts(true);
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], 1, T0));
        refused(&mut inv, B);
        assert_eq!(inv.invite().id, [4; 8], "not spent");
        // By a pasted reply.
        inv.on_reply(reply.clone(), &[A, c], 1, T0);
        assert_eq!((inv.join(), inv.stats.replies_refused), (None, 1));
        // No scripts: taken at n = 2 as J takes it.
        let (mut inv, _) = inviter();
        assert!(inv.on_join_request(B, &[4; 8], None, &[A, c], 1, T0));
        assert_eq!(inv.join(), Some((B, Step::Welcomed, false)));
        // A script since the join started, before its `Admit`: refused at the next tick.
        let _ = (inv.take_acts(), inv.take_notices());
        inv.note_scripts(true);
        inv.tick(&AgreeAt { members: vec![A, c], epoch: 1, final_height: 1, final_cut: None }, None, &|| None, T0);
        let acts = inv.take_acts();
        assert!(acts.contains(&Act::Refuse(B, refusal(SCRIPTS_PAST_TWO))), "{acts:?}");
        assert_eq!(inv.join(), None);
        // By address.
        let seed = [7; 32];
        let me = MemberKey(pe_net_crypto::identity::Identity::from_seed(&seed).public());
        let (inv, _) = inviter();
        let mut inv = Inviter { me, ..inv }.with_address(seed, "A's domain".into());
        let card = inv.address_tick(T0, Visibility::Internet, vec![me], vec![me, c], 1).flatten();
        let ticket = pe_net_crypto::status::StatusCard::verify(&card.expect("a card")).unwrap().ticket;
        inv.note_scripts(true);
        assert!(inv.on_join_request(B, &ticket, Some("192.168.1.20:24642".parse().unwrap()), &[me, c], 1, T0));
        refused(&mut inv, B);
        assert_eq!(inv.stats.by_address_refused, 1);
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
